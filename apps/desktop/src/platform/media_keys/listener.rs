//! Resolve only the selected load's GPUI root, outside the caller's window
//! update. Every native backend call runs outside BOTH `AppCell` and internal
//! `RefCell` borrows so reentrant Windows COM STA `WndProc` callbacks (such as
//! `WM_CLOSE` or `WM_POWERBROADCAST`) can never panic or bypass close guards.
#[cfg(any(target_os = "linux", target_os = "windows"))]
use super::Event;
use super::Publication;
#[cfg(target_os = "linux")]
use super::linux::Controls;
#[cfg(target_os = "windows")]
use super::windows::Controls;
#[cfg(any(target_os = "linux", target_os = "windows"))]
use gpui::{App, Entity, Render, Window};
use iris_app::LoadId;
use std::cell::RefCell;
#[cfg(any(target_os = "linux", target_os = "windows"))]
use std::rc::Rc;

pub(super) trait Backend: 'static {
    type Target: Copy;
    type Session;
    type ActiveHandle;

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    fn extract_target(window: &Window) -> Option<Self::Target>;
    fn session_load(session: &Self::Session) -> LoadId;
    fn session_matches(session: &Self::Session, target: Self::Target, load: LoadId) -> bool;
    fn open(&self, target: Self::Target, load: LoadId, state: Publication)
    -> Option<Self::Session>;
    fn publish(
        &self,
        session: &mut Self::Session,
        state: Publication,
    ) -> Result<Option<Self::ActiveHandle>, ()>;
    fn close_session(&self, session: Self::Session);
    /// Pure in-memory revocation invoked after releasing `RefCell` during a
    /// synchronous `publish` or `close` request. Must never perform blocking or
    /// reentrant native calls (such as WinRT SMTC STA calls).
    /// Returns `Some(handle)` if the backend retains a suspended handle for a
    /// same-load update (Linux MPRIS), or `None` to drop it immediately.
    fn revoke_handle(
        &self,
        _old_load: LoadId,
        _handle: Self::ActiveHandle,
        _next: Option<LoadId>,
    ) -> Option<Self::ActiveHandle> {
        None
    }
    fn is_active(&self, active: Option<&Self::ActiveHandle>) -> bool;
}

struct DriverState<B: Backend> {
    desired: Option<(LoadId, Publication)>,
    reset_session: bool,
    closed: bool,
    rev: u64,
    synced_rev: u64,
    active: Option<(LoadId, B::ActiveHandle)>,
    session: Option<B::Session>,
}

impl<B: Backend> Default for DriverState<B> {
    fn default() -> Self {
        Self {
            desired: None,
            reset_session: false,
            closed: false,
            rev: 0,
            synced_rev: 0,
            active: None,
            session: None,
        }
    }
}

pub(super) struct Shared<B: Backend> {
    state: RefCell<DriverState<B>>,
    backend: B,
}

impl<B: Backend> Shared<B> {
    fn new(backend: B) -> Self {
        Self {
            state: RefCell::new(DriverState::default()),
            backend,
        }
    }

    fn request_publish(&self, target: Option<LoadId>, state: Publication) -> bool {
        let next = target
            .filter(|_| state.playing.is_some())
            .map(|id| (id, state));
        let next_id = next.map(|(id, _)| id);
        let (rev, old_active) = {
            let mut st = self.state.borrow_mut();
            if st.closed {
                return false;
            }
            if st.desired.map(|(id, _)| id) != next_id {
                st.reset_session = true;
            }
            st.desired = next;
            st.rev = st.rev.wrapping_add(1);
            (st.rev, st.active.take())
        };
        if let Some((old_load, handle)) = old_active
            && let Some(retained) = self.backend.revoke_handle(old_load, handle, next_id)
        {
            let mut st = self.state.borrow_mut();
            if !st.closed && st.rev == rev && st.active.is_none() {
                st.active = Some((old_load, retained));
            }
        }
        true
    }

    fn request_close(&self) {
        let old_active = {
            let mut st = self.state.borrow_mut();
            st.closed = true;
            st.reset_session = true;
            st.desired = None;
            st.rev = st.rev.wrapping_add(1);
            st.active.take()
        };
        if let Some((old_load, handle)) = old_active {
            drop(self.backend.revoke_handle(old_load, handle, None));
        }
    }

    fn active(&self) -> bool {
        let st = self.state.borrow();
        !st.closed && self.backend.is_active(st.active.as_ref().map(|(_, h)| h))
    }

    fn is_superseded(&self, rev: u64) -> bool {
        let st = self.state.borrow();
        st.closed || st.rev != rev
    }

    fn return_or_close(&self, session: Option<B::Session>) {
        let to_close = {
            let mut st = self.state.borrow_mut();
            if st.closed {
                session
            } else {
                debug_assert!(st.session.is_none());
                st.session = session;
                None
            }
        };
        if let Some(session) = to_close {
            self.backend.close_session(session);
        }
    }

    /// Converges the checked-out native session to the latest requested state.
    /// Every `resolve` and `backend.*` call runs with ZERO `RefCell` borrows held.
    /// Returns `true` when permanently closed and the foreground driver may exit.
    fn drive_until_settled(&self, mut resolve: impl FnMut(LoadId) -> Option<B::Target>) -> bool {
        enum Work<S> {
            Done,
            Exit(Option<S>),
            CloseOnly {
                rev: u64,
                session: Option<S>,
            },
            Sync {
                rev: u64,
                id: LoadId,
                state: Publication,
                reset: bool,
                session: Option<S>,
            },
        }

        loop {
            let work = {
                let mut st = self.state.borrow_mut();
                if st.closed {
                    Work::Exit(st.session.take())
                } else if st.synced_rev == st.rev {
                    Work::Done
                } else {
                    let rev = st.rev;
                    let reset = std::mem::replace(&mut st.reset_session, false);
                    match st.desired {
                        None => Work::CloseOnly {
                            rev,
                            session: st.session.take(),
                        },
                        Some((id, state)) => Work::Sync {
                            rev,
                            id,
                            state,
                            reset,
                            session: st.session.take(),
                        },
                    }
                }
            };

            match work {
                Work::Done => return false,
                Work::Exit(session) => {
                    if let Some(session) = session {
                        self.backend.close_session(session);
                    }
                    return true;
                }
                Work::CloseOnly { rev, session } => {
                    if let Some(session) = session {
                        self.backend.close_session(session);
                    }
                    let mut st = self.state.borrow_mut();
                    if !st.closed && st.rev == rev {
                        st.synced_rev = rev;
                        return false;
                    }
                }
                Work::Sync {
                    rev,
                    id,
                    state,
                    reset,
                    mut session,
                } => {
                    // Close a superseded LoadId's session immediately before resolving
                    // or opening the replacement target (aligning Windows with Linux).
                    if let Some(existing) = session.take() {
                        if reset || B::session_load(&existing) != id {
                            self.backend.close_session(existing);
                        } else {
                            session = Some(existing);
                        }
                    }

                    if self.is_superseded(rev) {
                        self.return_or_close(session);
                        continue;
                    }

                    let target = resolve(id);

                    if self.is_superseded(rev) {
                        self.return_or_close(session);
                        continue;
                    }

                    let Some(target) = target else {
                        if let Some(existing) = session.take() {
                            self.backend.close_session(existing);
                        }
                        let mut st = self.state.borrow_mut();
                        if !st.closed && st.rev == rev {
                            st.synced_rev = rev;
                            return false;
                        }
                        continue;
                    };

                    if let Some(existing) = session.take() {
                        if B::session_matches(&existing, target, id) {
                            session = Some(existing);
                        } else {
                            self.backend.close_session(existing);
                        }
                    }

                    if self.is_superseded(rev) {
                        self.return_or_close(session);
                        continue;
                    }

                    if session.is_none() {
                        session = self.backend.open(target, id, state);
                    }

                    if self.is_superseded(rev) {
                        self.return_or_close(session);
                        continue;
                    }

                    let published_active = if let Some(s) = session.as_mut() {
                        match self.backend.publish(s, state) {
                            Ok(handle) => handle,
                            Err(()) => {
                                if let Some(bad) = session.take() {
                                    self.backend.close_session(bad);
                                }
                                None
                            }
                        }
                    } else {
                        None
                    };

                    let (discard_session, discard_handle) = {
                        let mut st = self.state.borrow_mut();
                        if st.closed {
                            (session, published_active)
                        } else if st.rev != rev {
                            st.session = session;
                            (None, published_active)
                        } else {
                            st.session = session;
                            st.active = published_active.map(|handle| (id, handle));
                            st.synced_rev = rev;
                            return false;
                        }
                    };
                    drop(discard_handle);
                    if let Some(session) = discard_session {
                        self.backend.close_session(session);
                    }
                }
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
pub(crate) struct Listener {
    shared: Rc<Shared<Controls>>,
    wake: async_channel::Sender<()>,
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
impl Listener {
    pub fn new<V: Render + 'static>(
        cx: &mut App,
        owner: impl Fn(&App, LoadId) -> Option<Entity<V>> + 'static,
        send: impl Fn(Event) -> bool + Send + Sync + 'static,
    ) -> Self {
        let shared = Rc::new(Shared::new(Controls::new(cx, send)));
        let (wake, receiver) = async_channel::bounded(1);
        let task_shared = Rc::clone(&shared);
        cx.spawn(async move |cx| {
            while receiver.recv().await.is_ok() {
                let exited = task_shared.drive_until_settled(|id| {
                    // AppCell is borrowed ONLY to read the window handle, then
                    // released before any native WinRT/D-Bus call executes.
                    cx.update(|cx| {
                        owner(cx, id).and_then(|entity| {
                            cx.with_window(entity.entity_id(), |window, _| {
                                if window.root::<V>().flatten().as_ref() != Some(&entity) {
                                    return None;
                                }
                                Controls::extract_target(window)
                            })
                            .flatten()
                        })
                    })
                });
                if exited {
                    break;
                }
            }
            task_shared.request_close();
            task_shared.drive_until_settled(|_| None);
        })
        .detach();

        Self { shared, wake }
    }

    pub fn publish(&self, target: Option<LoadId>, state: Publication) {
        if self.shared.request_publish(target, state) {
            let _ = self.wake.try_send(());
        }
    }

    pub fn active(&self) -> bool {
        self.shared.active()
    }
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
impl Drop for Listener {
    fn drop(&mut self) {
        // Pure in-memory revocation; native session teardown runs on the
        // foreground publisher task outside AppCell and RefCell borrows.
        self.shared.request_close();
        self.wake.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::media_keys::{
        Event, Key,
        buttons::{Button, SendEvent},
    };
    use std::{
        cell::Cell,
        collections::VecDeque,
        rc::{Rc, Weak},
        sync::{Arc, mpsc},
    };

    fn load(n: u64) -> LoadId {
        let mut player = iris_app::Player::default();
        let mut id = player.open("a".into()).unwrap().id();
        for _ in 1..n {
            id = player.open("a".into()).unwrap().id();
        }
        id
    }

    fn pub_state(generation: u64, playing: Option<bool>) -> Publication {
        Publication {
            generation,
            playing,
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Op {
        Open(u64, u64),
        Publish(u64, u64, bool),
        Close(u64, u64),
    }

    struct FakeSession {
        window: u64,
        load: LoadId,
        load_num: u64,
        live_count: Rc<Cell<usize>>,
    }

    type ReentrantAction = Box<dyn FnOnce(&Shared<ReentrantBackend>)>;

    struct ReentrantBackend {
        send: SendEvent,
        app_borrowed: Rc<Cell<bool>>,
        self_shared: RefCell<Weak<Shared<Self>>>,
        log: RefCell<Vec<Op>>,
        live_sessions: Rc<Cell<usize>>,
        load_nums: RefCell<Vec<(LoadId, u64)>>,
        reentrant_actions: RefCell<VecDeque<ReentrantAction>>,
        fail_next_publish: Cell<bool>,
    }

    impl ReentrantBackend {
        fn new(
            app_borrowed: Rc<Cell<bool>>,
            send: SendEvent,
            loads: &[(LoadId, u64)],
        ) -> Rc<Shared<Self>> {
            let shared = Rc::new(Shared::new(Self {
                send,
                app_borrowed,
                self_shared: RefCell::new(Weak::new()),
                log: RefCell::new(Vec::new()),
                live_sessions: Rc::new(Cell::new(0)),
                load_nums: RefCell::new(loads.to_vec()),
                reentrant_actions: RefCell::new(VecDeque::new()),
                fail_next_publish: Cell::new(false),
            }));
            *shared.backend.self_shared.borrow_mut() = Rc::downgrade(&shared);
            shared
        }

        fn load_num(&self, id: LoadId) -> u64 {
            self.load_nums
                .borrow()
                .iter()
                .find_map(|(k, v)| (*k == id).then_some(*v))
                .expect("registered test LoadId")
        }

        fn assert_no_borrows_and_maybe_reenter(&self) {
            assert!(
                !self.app_borrowed.get(),
                "native SMTC call must NEVER execute while AppCell is borrowed"
            );
            let shared = self
                .self_shared
                .borrow()
                .upgrade()
                .expect("shared driver alive during backend call");
            assert!(
                shared.state.try_borrow_mut().is_ok(),
                "native SMTC call must NEVER execute while RefCell<DriverState> is borrowed"
            );
            let action = self.reentrant_actions.borrow_mut().pop_front();
            if let Some(action) = action {
                action(&shared);
            }
        }
    }

    impl Backend for ReentrantBackend {
        type Target = u64;
        type Session = FakeSession;
        type ActiveHandle = Arc<Button>;

        #[cfg(any(target_os = "linux", target_os = "windows"))]
        fn extract_target(_: &Window) -> Option<Self::Target> {
            None
        }

        fn session_load(session: &Self::Session) -> LoadId {
            session.load
        }

        fn session_matches(session: &Self::Session, target: Self::Target, load: LoadId) -> bool {
            session.window == target && session.load == load
        }

        fn open(
            &self,
            target: Self::Target,
            load: LoadId,
            _state: Publication,
        ) -> Option<Self::Session> {
            let num = self.load_num(load);
            self.log.borrow_mut().push(Op::Open(target, num));
            self.live_sessions.set(self.live_sessions.get() + 1);
            self.assert_no_borrows_and_maybe_reenter();
            Some(FakeSession {
                window: target,
                load,
                load_num: num,
                live_count: Rc::clone(&self.live_sessions),
            })
        }

        fn publish(
            &self,
            session: &mut Self::Session,
            state: Publication,
        ) -> Result<Option<Self::ActiveHandle>, ()> {
            let Some(playing) = state.playing else {
                return Err(());
            };
            self.log
                .borrow_mut()
                .push(Op::Publish(session.window, session.load_num, playing));
            let button = Button::bind(state, &self.send);
            self.assert_no_borrows_and_maybe_reenter();
            if self.fail_next_publish.replace(false) {
                return Err(());
            }
            Ok(button)
        }

        fn close_session(&self, session: Self::Session) {
            self.log
                .borrow_mut()
                .push(Op::Close(session.window, session.load_num));
            self.assert_no_borrows_and_maybe_reenter();
            session.live_count.set(session.live_count.get() - 1);
        }

        fn is_active(&self, active: Option<&Self::ActiveHandle>) -> bool {
            active.is_some()
        }
    }

    #[test]
    fn load_id_switch_closes_superseded_session_even_on_same_window_and_across_windows() {
        let (l1, l2, l3) = (load(1), load(2), load(3));
        let app_borrowed = Rc::new(Cell::new(false));
        let (tx, rx) = mpsc::sync_channel(4);
        let send: SendEvent = Arc::new(move |ev: Event| tx.try_send(ev).is_ok());
        let shared =
            ReentrantBackend::new(Rc::clone(&app_borrowed), send, &[(l1, 1), (l2, 2), (l3, 3)]);

        let resolve = |id: LoadId| {
            app_borrowed.set(true);
            let target = if id == l1 || id == l2 {
                Some(10)
            } else {
                Some(20)
            };
            app_borrowed.set(false);
            target
        };

        // 1. Publish Load 1 on Window 10.
        app_borrowed.set(true);
        assert!(shared.request_publish(Some(l1), pub_state(1, Some(true))));
        app_borrowed.set(false);
        assert!(!shared.drive_until_settled(resolve));
        assert!(shared.active());
        let weak_btn_1 = {
            let st = shared.state.borrow();
            Arc::downgrade(&st.active.as_ref().unwrap().1)
        };
        assert!(Button::press(&weak_btn_1, Key::Pause));
        assert_eq!(rx.try_recv().unwrap().generation, 1);

        // 2. Switch to Load 2 on the SAME Window 10 -> synchronous button drop &
        //    immediate LoadId-aware close of Load 1 before opening Load 2.
        app_borrowed.set(true);
        assert!(shared.request_publish(Some(l2), pub_state(2, Some(true))));
        assert!(!shared.active());
        assert!(!Button::press(&weak_btn_1, Key::Pause));
        app_borrowed.set(false);
        assert!(!shared.drive_until_settled(resolve));
        assert!(shared.active());

        // 3. Window 10 closes and falls back to paused Load 3 on Window 20.
        app_borrowed.set(true);
        assert!(shared.request_publish(Some(l3), pub_state(3, Some(false))));
        assert!(!shared.active());
        app_borrowed.set(false);
        assert!(!shared.drive_until_settled(resolve));
        assert!(shared.active());

        assert_eq!(
            *shared.backend.log.borrow(),
            vec![
                Op::Open(10, 1),
                Op::Publish(10, 1, true),
                Op::Close(10, 1),
                Op::Open(10, 2),
                Op::Publish(10, 2, true),
                Op::Close(10, 2),
                Op::Open(20, 3),
                Op::Publish(20, 3, false),
            ]
        );
        assert_eq!(shared.backend.live_sessions.get(), 1);

        // 4. Clean close (simulating MediaTargets::quit under AppCell borrow).
        app_borrowed.set(true);
        shared.request_close();
        assert!(!shared.active());
        assert_eq!(shared.backend.live_sessions.get(), 1);
        app_borrowed.set(false);
        assert!(shared.drive_until_settled(resolve));
        assert_eq!(shared.backend.live_sessions.get(), 0);
        assert_eq!(shared.backend.log.borrow().last(), Some(&Op::Close(20, 3)));
    }

    #[test]
    fn reentrant_wm_close_and_quit_during_native_calls_never_panic_or_leak() {
        let (l1, l2, l3) = (load(1), load(2), load(3));
        let app_borrowed = Rc::new(Cell::new(false));
        let (tx, _rx) = mpsc::sync_channel(4);
        let send: SendEvent = Arc::new(move |ev: Event| tx.try_send(ev).is_ok());
        let shared =
            ReentrantBackend::new(Rc::clone(&app_borrowed), send, &[(l1, 1), (l2, 2), (l3, 3)]);

        // Reentrant action 1: during Open(Window 10, Load 1), WM_CLOSE switches to Load 2 on Window 20.
        shared
            .backend
            .reentrant_actions
            .borrow_mut()
            .push_back(Box::new(move |s| {
                s.request_publish(Some(l2), pub_state(2, Some(false)));
            }));
        // Reentrant action 2: during Publish(Window 20, Load 2), another switch to Load 3 on Window 30.
        // Note: Close(10, 1) happens first, then Open(20, 2), then Publish(20, 2) -> queue no-op for Close & Open.
        shared
            .backend
            .reentrant_actions
            .borrow_mut()
            .push_back(Box::new(|_| {})); // Close(10, 1)
        shared
            .backend
            .reentrant_actions
            .borrow_mut()
            .push_back(Box::new(|_| {})); // Open(20, 2)
        shared
            .backend
            .reentrant_actions
            .borrow_mut()
            .push_back(Box::new(move |s| {
                s.request_publish(Some(l3), pub_state(3, Some(true)));
            }));

        app_borrowed.set(true);
        assert!(shared.request_publish(Some(l1), pub_state(1, Some(true))));
        app_borrowed.set(false);

        let resolve = |id: LoadId| {
            app_borrowed.set(true);
            let w = if id == l1 {
                10
            } else if id == l2 {
                20
            } else {
                30
            };
            app_borrowed.set(false);
            Some(w)
        };

        assert!(!shared.drive_until_settled(resolve));
        assert!(shared.active());
        assert_eq!(shared.backend.live_sessions.get(), 1);
        assert_eq!(
            *shared.backend.log.borrow(),
            vec![
                Op::Open(10, 1),
                Op::Close(10, 1),
                Op::Open(20, 2),
                Op::Publish(20, 2, false),
                Op::Close(20, 2),
                Op::Open(30, 3),
                Op::Publish(30, 3, true),
            ]
        );

        // Reentrant quit arriving inside a publish update must close and exit cleanly.
        shared
            .backend
            .reentrant_actions
            .borrow_mut()
            .push_back(Box::new(|s| {
                s.request_close();
            }));
        app_borrowed.set(true);
        assert!(shared.request_publish(Some(l3), pub_state(4, Some(false))));
        app_borrowed.set(false);
        assert!(shared.drive_until_settled(resolve));
        assert!(!shared.active());
        assert_eq!(shared.backend.live_sessions.get(), 0);
        // Subsequent publish after close is ignored cleanly.
        assert!(!shared.request_publish(Some(l3), pub_state(5, Some(true))));
    }

    #[test]
    fn missing_target_or_publish_error_closes_session_without_borrows() {
        let l1 = load(1);
        let app_borrowed = Rc::new(Cell::new(false));
        let (tx, _rx) = mpsc::sync_channel(4);
        let send: SendEvent = Arc::new(move |ev: Event| tx.try_send(ev).is_ok());
        let shared = ReentrantBackend::new(Rc::clone(&app_borrowed), send, &[(l1, 1)]);

        assert!(shared.request_publish(Some(l1), pub_state(1, Some(true))));
        assert!(!shared.drive_until_settled(|_| Some(10)));
        assert!(shared.active());
        assert_eq!(shared.backend.live_sessions.get(), 1);

        // Publish failure closes the broken session cleanly.
        shared.backend.fail_next_publish.set(true);
        assert!(shared.request_publish(Some(l1), pub_state(2, Some(false))));
        assert!(!shared.drive_until_settled(|_| Some(10)));
        assert!(!shared.active());
        assert_eq!(shared.backend.live_sessions.get(), 0);

        // Re-open, then target disappears (window closed) -> session closes cleanly.
        assert!(shared.request_publish(Some(l1), pub_state(3, Some(true))));
        assert!(!shared.drive_until_settled(|_| Some(10)));
        assert_eq!(shared.backend.live_sessions.get(), 1);
        assert!(shared.request_publish(Some(l1), pub_state(4, Some(false))));
        assert!(!shared.drive_until_settled(|_| None));
        assert!(!shared.active());
        assert_eq!(shared.backend.live_sessions.get(), 0);
    }

    #[test]
    fn rapid_same_tick_roundtrip_and_linux_suspend_retire_preserve_session_lifetime() {
        let (l1, l2) = (load(1), load(2));
        let app_borrowed = Rc::new(Cell::new(false));
        let (tx, _rx) = mpsc::sync_channel(4);
        let send: SendEvent = Arc::new(move |ev: Event| tx.try_send(ev).is_ok());
        let shared = ReentrantBackend::new(Rc::clone(&app_borrowed), send, &[(l1, 1), (l2, 2)]);

        // Establish Load 1 on Window 10.
        assert!(shared.request_publish(Some(l1), pub_state(1, Some(true))));
        assert!(!shared.drive_until_settled(|_| Some(10)));
        shared.backend.log.borrow_mut().clear();

        // Same-tick l1 -> l2 -> l1 roundtrip must still close the prior l1 session
        // before opening a fresh one (reset_session).
        assert!(shared.request_publish(Some(l2), pub_state(2, Some(true))));
        assert!(shared.request_publish(Some(l1), pub_state(3, Some(true))));
        assert!(!shared.drive_until_settled(|_| Some(10)));
        assert_eq!(
            *shared.backend.log.borrow(),
            vec![Op::Close(10, 1), Op::Open(10, 1), Op::Publish(10, 1, true)]
        );
        assert_eq!(shared.backend.live_sessions.get(), 1);

        // Exercise Linux-like revoke_handle retention on same-load suspend followed by
        // cross-load retire in the same synchronous tick.
        struct SuspendRetireBackend {
            events: RefCell<Vec<&'static str>>,
        }
        impl Backend for SuspendRetireBackend {
            type Target = ();
            type Session = (LoadId, Rc<Cell<bool>>);
            type ActiveHandle = Rc<Cell<bool>>;
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            fn extract_target(_: &Window) -> Option<()> {
                Some(())
            }
            fn session_load((id, _): &Self::Session) -> LoadId {
                *id
            }
            fn session_matches((old, _): &Self::Session, (): (), load: LoadId) -> bool {
                *old == load
            }
            fn open(&self, (): (), load: LoadId, _: Publication) -> Option<Self::Session> {
                Some((load, Rc::new(Cell::new(true))))
            }
            fn publish(
                &self,
                (_, active): &mut Self::Session,
                state: Publication,
            ) -> Result<Option<Self::ActiveHandle>, ()> {
                if state.playing.is_none() {
                    return Err(());
                }
                active.set(state.generation != 0);
                Ok(Some(Rc::clone(active)))
            }
            fn revoke_handle(
                &self,
                old_load: LoadId,
                handle: Self::ActiveHandle,
                next: Option<LoadId>,
            ) -> Option<Self::ActiveHandle> {
                handle.set(false);
                if next == Some(old_load) {
                    self.events.borrow_mut().push("suspend");
                    Some(handle)
                } else {
                    self.events.borrow_mut().push("retire");
                    None
                }
            }
            fn close_session(&self, (_, active): Self::Session) {
                active.set(false);
                self.events.borrow_mut().push("close");
            }
            fn is_active(&self, active: Option<&Self::ActiveHandle>) -> bool {
                active.is_some_and(|flag| flag.get())
            }
        }

        let mpris = Shared::new(SuspendRetireBackend {
            events: RefCell::new(Vec::new()),
        });
        assert!(mpris.request_publish(Some(l1), pub_state(1, Some(true))));
        assert!(!mpris.drive_until_settled(|_| Some(())));
        assert!(mpris.active());
        // Same-load update suspends synchronously and marks inactive immediately.
        assert!(mpris.request_publish(Some(l1), pub_state(2, Some(false))));
        assert!(!mpris.active());
        // Cross-load switch before drive_until_settled still retires synchronously!
        assert!(mpris.request_publish(Some(l2), pub_state(3, Some(true))));
        assert!(!mpris.active());
        assert_eq!(*mpris.backend.events.borrow(), vec!["suspend", "retire"]);
        assert!(!mpris.drive_until_settled(|_| Some(())));
        assert!(mpris.active());
        assert_eq!(
            *mpris.backend.events.borrow(),
            vec!["suspend", "retire", "close"]
        );
    }
}
