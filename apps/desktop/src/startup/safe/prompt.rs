//! Mounted by ui::windows before creating an ordinary Desktop or any of its
//! services. Closing this window, losing the sender or Escape means cancel.
use super::{
    super::{kit, sources::SourceRoot},
    session::Session,
};
use crate::{
    platform,
    startup::{
        self,
        safe::{Choice, Offer, Review},
    },
};
use futures::channel::oneshot;
use gpui::{
    App, AsyncApp, Context, FocusHandle, KeyDownEvent, Role, Window, WindowBounds, WindowHandle,
    div, prelude::*, px, rgb, size,
};
use std::{
    cell::Cell,
    rc::Rc,
    sync::{Arc, Condvar, Mutex},
};

enum PromptPhase<R, S> {
    Waiting(R),
    Starting,
    Ready(S),
    HandedOff,
    Finished(Result<(), &'static str>),
}

struct PromptState<R, S> {
    phase: PromptPhase<R, S>,
    quit: bool,
}

struct PromptGate<R, S> {
    state: Mutex<PromptState<R, S>>,
    changed: Condvar,
}

impl<R, S> PromptGate<R, S> {
    fn waiting(review: R) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(PromptState {
                phase: PromptPhase::Waiting(review),
                quit: false,
            }),
            changed: Condvar::new(),
        })
    }

    fn handed_off() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(PromptState {
                phase: PromptPhase::HandedOff,
                quit: false,
            }),
            changed: Condvar::new(),
        })
    }

    fn mark_quit(&self) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if matches!(
            state.phase,
            PromptPhase::HandedOff | PromptPhase::Finished(_)
        ) {
            return false;
        }
        state.quit = true;
        self.changed.notify_all();
        true
    }

    fn quit_requested(&self) -> bool {
        self.state.lock().is_ok_and(|state| state.quit)
    }

    fn begin_choice(&self) -> Option<R> {
        let Ok(mut state) = self.state.lock() else {
            return None;
        };
        if state.quit || !matches!(state.phase, PromptPhase::Waiting(_)) {
            return None;
        }
        match std::mem::replace(&mut state.phase, PromptPhase::Starting) {
            PromptPhase::Waiting(review) => Some(review),
            other => {
                state.phase = other;
                None
            }
        }
    }

    fn complete_start(
        &self,
        started: Result<Option<S>, &'static str>,
        finish_session: impl FnOnce(S) -> Result<(), &'static str>,
    ) -> Result<bool, &'static str> {
        let cleanup_session = {
            let Ok(mut state) = self.state.lock() else {
                return Err("startup recovery shutdown failed");
            };
            match started {
                Ok(Some(session)) if !state.quit => {
                    state.phase = PromptPhase::Ready(session);
                    self.changed.notify_all();
                    return Ok(true);
                }
                Ok(Some(session)) => session,
                Ok(None) => {
                    state.phase = PromptPhase::Finished(Ok(()));
                    self.changed.notify_all();
                    return Ok(false);
                }
                Err(error) => {
                    let quit = state.quit;
                    state.phase = PromptPhase::Finished(Ok(()));
                    self.changed.notify_all();
                    return if quit { Ok(false) } else { Err(error) };
                }
            }
        };
        let cleaned = finish_session(cleanup_session);
        if let Ok(mut state) = self.state.lock() {
            state.phase = PromptPhase::Finished(cleaned);
            self.changed.notify_all();
        }
        Ok(false)
    }

    fn take_ready(&self) -> Option<S> {
        let Ok(mut state) = self.state.lock() else {
            return None;
        };
        if state.quit || !matches!(state.phase, PromptPhase::Ready(_)) {
            return None;
        }
        match std::mem::replace(&mut state.phase, PromptPhase::HandedOff) {
            PromptPhase::Ready(session) => {
                self.changed.notify_all();
                Some(session)
            }
            other => {
                state.phase = other;
                None
            }
        }
    }

    fn abort_and_finish(
        &self,
        cancel_review: impl FnOnce(R) -> Result<(), &'static str>,
        finish_session: impl FnOnce(S) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        enum Work<R, S> {
            Review(R),
            Session(S),
            Done(Result<(), &'static str>),
        }
        let work = {
            let Ok(mut state) = self.state.lock() else {
                return Err("startup recovery shutdown failed");
            };
            state.quit = true;
            self.changed.notify_all();
            loop {
                match &state.phase {
                    PromptPhase::HandedOff => break Work::Done(Ok(())),
                    PromptPhase::Finished(result) => break Work::Done(*result),
                    PromptPhase::Waiting(_) => {
                        match std::mem::replace(&mut state.phase, PromptPhase::Starting) {
                            PromptPhase::Waiting(review) => break Work::Review(review),
                            _ => unreachable!(),
                        }
                    }
                    PromptPhase::Ready(_) => {
                        match std::mem::replace(&mut state.phase, PromptPhase::Starting) {
                            PromptPhase::Ready(session) => break Work::Session(session),
                            _ => unreachable!(),
                        }
                    }
                    PromptPhase::Starting => {
                        let Ok(next) = self.changed.wait(state) else {
                            return Err("startup recovery shutdown failed");
                        };
                        state = next;
                    }
                }
            }
        };
        let cleaned = match work {
            Work::Done(result) => return result,
            Work::Review(review) => cancel_review(review),
            Work::Session(session) => finish_session(session),
        };
        if let Ok(mut state) = self.state.lock() {
            state.phase = PromptPhase::Finished(cleaned);
            self.changed.notify_all();
        }
        cleaned
    }
}

pub(super) struct PromptShutdown(Arc<PromptGate<Box<Review>, (Box<Session>, SourceRoot)>>);

impl PromptShutdown {
    pub(super) fn finish(&self) -> Result<(), &'static str> {
        self.0.abort_and_finish(
            |review| review.choose(Choice::Cancel).map(|_| ()),
            |(session, _)| session.finish(),
        )
    }
}

pub(super) enum Launch {
    Prepared(Box<Session>, SourceRoot),
    Prompt(Box<Review>, Offer),
}

pub(super) struct ActiveLaunch(ActiveLaunchKind);

enum ActiveLaunchKind {
    Prepared(Box<Session>, SourceRoot),
    Prompt(
        Arc<PromptGate<Box<Review>, (Box<Session>, SourceRoot)>>,
        Offer,
    ),
}

impl Launch {
    pub(super) fn prepare(
        scope: startup::Scope,
        batch: &iris_app::LocalBatch,
    ) -> Result<Option<Self>, &'static str> {
        let Some(review) = Review::inspect(scope, batch)? else {
            return Ok(None);
        };
        if let Some(offer) = review.offer() {
            return Ok(Some(Self::Prompt(Box::new(review), offer)));
        }
        let start = review
            .choose(Choice::Automatic)?
            .ok_or("missing startup selection")?;
        let source = SourceRoot::capture(&start.scope);
        let session = futures::executor::block_on(Session::start(start))?;
        if session.maintenance() {
            session.finish_maintenance()?;
            return Ok(None);
        }
        #[cfg(feature = "devtools")]
        if session
            .scope()
            .fixture
            .as_ref()
            .is_some_and(|f| f.action != startup::Operation::Window)
        {
            let result = futures::executor::block_on(super::restart::run(&session));
            session.finish()?;
            result?;
            return Ok(None);
        }
        Ok(Some(Self::Prepared(Box::new(session), source)))
    }

    pub(super) fn cancel(self) -> Result<(), &'static str> {
        match self {
            Self::Prepared(session, _) => session.finish(),
            Self::Prompt(review, _) => review.choose(Choice::Cancel).map(|_| ()),
        }
    }

    pub(super) fn associations(&self) -> bool {
        matches!(self, Self::Prepared(session, _) if session.associations())
    }

    pub(super) fn split_shutdown(self) -> (ActiveLaunch, PromptShutdown) {
        match self {
            Self::Prepared(session, source) => (
                ActiveLaunch(ActiveLaunchKind::Prepared(session, source)),
                PromptShutdown(PromptGate::handed_off()),
            ),
            Self::Prompt(review, offer) => {
                let gate = PromptGate::waiting(review);
                (
                    ActiveLaunch(ActiveLaunchKind::Prompt(Arc::clone(&gate), offer)),
                    PromptShutdown(gate),
                )
            }
        }
    }
}

impl ActiveLaunch {
    pub(super) fn open(
        self,
        cx: &mut App,
        outcome: Rc<Cell<Result<(), &'static str>>>,
        connect: impl FnOnce(&mut App, Session, SourceRoot) + 'static,
    ) {
        match self.0 {
            ActiveLaunchKind::Prepared(session, source) => connect(cx, *session, source),
            ActiveLaunchKind::Prompt(gate, offer) => {
                let prompt_window: Rc<Cell<Option<WindowHandle<Prompt>>>> =
                    Rc::new(Cell::new(None));
                let quit_window = Rc::clone(&prompt_window);
                let quit_gate = Arc::clone(&gate);
                let quit_outcome = Rc::clone(&outcome);
                cx.on_app_quit(move |cx| {
                    if let Some(handle) = quit_window.take() {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    }
                    let cleanup = quit_gate.mark_quit().then(|| {
                        quit_outcome.set(Ok(()));
                        let gate = Arc::clone(&quit_gate);
                        cx.background_executor().spawn(async move {
                            let _ = gate.abort_and_finish(
                                |review| review.choose(Choice::Cancel).map(|_| ()),
                                |(session, _)| session.finish(),
                            );
                        })
                    });
                    async move {
                        if let Some(task) = cleanup {
                            task.await;
                        }
                    }
                })
                .detach();
                cx.spawn(async move |cx| {
                    let choice = ask(cx, offer, prompt_window).await;
                    let Some(review) = gate.begin_choice() else {
                        return;
                    };
                    let start_gate = Arc::clone(&gate);
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            let started = match review.choose(choice.unwrap_or(Choice::Cancel)) {
                                Ok(Some(start)) => {
                                    let source = SourceRoot::capture(&start.scope);
                                    Session::start(start)
                                        .await
                                        .map(|session| Some((Box::new(session), source)))
                                }
                                Ok(None) => choice.map(|_| None),
                                Err(error) => Err(error),
                            };
                            start_gate.complete_start(started, |(session, _)| session.finish())
                        })
                        .await;
                    match result {
                        Ok(true) => cx.update(|cx| {
                            if let Some((session, source)) = gate.take_ready() {
                                connect(cx, *session, source);
                            }
                        }),
                        stopped => {
                            if !gate.quit_requested() {
                                outcome.set(stopped.map(|_| ()));
                                cx.update(|cx| cx.quit());
                            }
                        }
                    }
                })
                .detach();
            }
        }
    }
}

impl super::Windows {
    /// Only the initial native window, after GPUI has drawn it. A failed
    /// peer or a later playback error must not count as a startup failure.
    pub(super) fn window_ready(handle: gpui::WindowHandle<super::Desktop>, cx: &mut App) {
        let windows = cx.global_mut::<Self>();
        let Some(attempt) = windows.startup.take() else {
            return;
        };
        let pending = windows.profile.as_ref().and_then(|client| {
            client
                .acknowledge_startup(move |profile| attempt.ready(profile))
                .ok()
        });
        cx.spawn(async move |cx| {
            if let Some(pending) = pending
                && matches!(pending.recv().await, Ok(Ok(())))
            {
                return;
            }
            let _ = handle.update(cx, |view, _, cx| {
                view.message = Some("启动记录未能更新。下次打开这份资料时，可能再次提示安全模式。");
                cx.notify();
            });
        })
        .detach();
    }
}

struct Prompt {
    offer: Offer,
    appearance: kit::Appearance,
    focus: [FocusHandle; 3],
    answer: Option<oneshot::Sender<Choice>>,
}

async fn ask(
    cx: &mut AsyncApp,
    offer: Offer,
    window_slot: Rc<Cell<Option<WindowHandle<Prompt>>>>,
) -> Result<Choice, &'static str> {
    let options = cx.update(|cx| {
        let mut options = platform::options(cx);
        options.window_bounds = Some(WindowBounds::centered(None, size(px(520.), px(325.)), cx));
        options.titlebar = Some(gpui::TitlebarOptions {
            title: Some("Iris Next".into()),
            ..Default::default()
        });
        options.app_owns_titlebar_drag = false;
        options
    });
    let (sender, answer) = oneshot::channel();
    let handle = cx
        .open_window(options, move |window, cx| {
            let appearance = kit::install_fonts(cx);
            cx.new(|cx| {
                let focus =
                    [0, 1, 2].map(|index| cx.focus_handle().tab_index(index).tab_stop(true));
                window.focus(&focus[0], cx);
                Prompt {
                    offer,
                    appearance,
                    focus,
                    answer: Some(sender),
                }
            })
        })
        .await
        .map_err(|_| "cannot show recovery. Try --safe-mode without a profile")?;
    window_slot.set(Some(handle));
    let _ = handle.update(cx, |view, window, cx| {
        if window.modifiers().shift {
            view.respond(Choice::Safe, window);
            return;
        }
        #[cfg(windows)]
        platform::request_foreground(window);
        #[cfg(not(windows))]
        window.activate_window();
        cx.activate(true);
    });
    let choice = answer.await.unwrap_or(Choice::Cancel);
    window_slot.set(None);
    Ok(choice)
}

impl Prompt {
    fn respond(&mut self, choice: Choice, window: &mut Window) {
        if let Some(sender) = self.answer.take() {
            let _ = sender.send(choice);
            window.remove_window();
        }
    }
}

impl Render for Prompt {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let a = self.appearance;
        let colors = a.colors();
        let title = match self.offer {
            Offer::Repeated => a.label("连续两次未能启动", "Two starts did not finish"),
            Offer::Unreadable => a.label("无法读取启动记录", "Cannot read the startup record"),
        };
        let detail = match self.offer {
            Offer::Repeated => a.label(
                "安全模式只播放本地媒体，不载入这份资料或插件。退出后重新打开这份资料，可再次尝试普通启动。",
                "Safe mode plays local media without this profile or plugins. Reopen the profile later to try a normal start.",
            ),
            Offer::Unreadable => a.label(
                "已保留原记录。可以先用安全模式播放本地媒体，修复记录后再打开这份资料。",
                "The record was preserved. Play local media in safe mode or repair the record before reopening this profile.",
            ),
        };
        let row = |index: usize, id: &'static str, name: &'static str, choice| {
            kit::row(
                a,
                kit::Row {
                    id: id.into(),
                    name: name.into(),
                    hint: "".into(),
                    state: kit::ControlState::default(),
                },
                &self.focus[index],
                cx,
                move |view, window, _| view.respond(choice, window),
            )
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .justify_center()
            .gap_2()
            .p_5()
            .bg(rgb(colors.window))
            .text_color(rgb(colors.text))
            .text_size(px(a.metrics().text))
            .id("startup-recovery")
            .role(Role::Dialog)
            .aria_label(title)
            .aria_description(detail)
            .on_key_down(cx.listener(|view, key: &KeyDownEvent, window, cx| {
                match key.keystroke.key.as_str() {
                    "escape" => view.respond(Choice::Cancel, window),
                    "tab" if key.keystroke.modifiers.shift => window.focus_prev(cx),
                    "tab" => window.focus_next(cx),
                    _ => return,
                }
                window.prevent_default();
                cx.stop_propagation();
            }))
            .child(div().text_lg().child(title))
            .child(div().text_color(rgb(colors.muted)).child(detail))
            .child(row(
                0,
                "startup-safe",
                a.label("进入安全模式", "Enter safe mode"),
                Choice::Safe,
            ))
            .when(self.offer == Offer::Repeated, |v| {
                v.child(row(
                    1,
                    "startup-retry",
                    a.label("重试普通启动", "Retry normal start"),
                    Choice::Normal,
                ))
            })
            .child(row(
                2,
                "startup-cancel",
                a.label("退出", "Quit"),
                Choice::Cancel,
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::executor::block_on;
    use std::ffi::OsString;

    #[test]
    fn ordinary_window_acknowledgement_survives_immediate_close_and_drains_before_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let inspect = |init: bool| {
            let args = [OsString::from("--profile-dir"), root.as_os_str().to_owned()]
                .into_iter()
                .chain(init.then(|| OsString::from("--init-profile")));
            let (launch, request) = startup::parse_with_profile(args).unwrap();
            let scope = startup::Scope::acquire(launch.mode)
                .unwrap()
                .select(request, &[])
                .unwrap();
            Review::inspect_with(scope, || false).unwrap()
        };
        let start = |review: Review, choice| {
            block_on(Session::start(review.choose(choice).unwrap().unwrap())).unwrap()
        };
        start(inspect(true), Choice::Automatic)
            .finish_maintenance()
            .unwrap();
        for _ in 0..2 {
            let session = start(inspect(false), Choice::Automatic);
            assert!(session.startup.is_some());
            session.finish().unwrap();
        }
        assert_eq!(inspect(false).offer(), Some(Offer::Repeated));
        let safe = start(inspect(false), Choice::Safe);
        assert!(safe.client().is_none());
        assert!(safe.startup.is_none());
        assert!(!safe.associations());
        safe.finish().unwrap();
        let mut normal = start(inspect(false), Choice::Normal);
        assert!(normal.associations());
        let client = normal.client().unwrap();
        let receipt = normal.startup.take().unwrap();
        drop(
            client
                .acknowledge_startup(move |profile| receipt.ready(profile))
                .unwrap(),
        );
        normal.finish().unwrap();
        assert_eq!(
            std::fs::read(root.join("iris-next/startup-attempts")).unwrap(),
            b"iris-next-start-v1\n0\n"
        );
        assert_eq!(inspect(false).offer(), None);
    }

    #[test]
    fn prompt_gate_drains_review_and_in_flight_session_on_native_quit() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // 1. Native quit while waiting on the recovery dialog cancels Review (calling Scope::finish)
        //    and blocks any late choice from running; post-loop replay is idempotent.
        let gate = PromptGate::<&'static str, &'static str>::waiting("review");
        assert!(gate.mark_quit());
        assert!(gate.begin_choice().is_none());
        let cancels = AtomicUsize::new(0);
        let finishes = AtomicUsize::new(0);
        assert_eq!(
            gate.abort_and_finish(
                |r| {
                    assert_eq!(r, "review");
                    cancels.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
                |_| {
                    finishes.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            ),
            Ok(())
        );
        assert_eq!(
            gate.abort_and_finish(|_| Err("twice"), |_| Err("twice")),
            Ok(())
        );
        assert_eq!(
            (
                cancels.load(Ordering::SeqCst),
                finishes.load(Ordering::SeqCst)
            ),
            (1, 0)
        );

        // 2. Native quit while Session::start is in flight waits for background start
        //    and runs Session::finish explicitly instead of dropping implicitly.
        let gate = PromptGate::<&'static str, &'static str>::waiting("review");
        assert_eq!(gate.begin_choice(), Some("review"));
        let finishes = Arc::new(AtomicUsize::new(0));
        let (done, cleaned) = std::thread::scope(|s| {
            let gate_bg = Arc::clone(&gate);
            let finishes_bg = Arc::clone(&finishes);
            let quit = s.spawn(move || {
                gate_bg.abort_and_finish(|_| Err("unexpected"), |_| Err("unexpected"))
            });
            assert!(gate.mark_quit());
            let started = gate.complete_start(Ok(Some("session")), |sess| {
                assert_eq!(sess, "session");
                finishes_bg.fetch_add(1, Ordering::SeqCst);
                Ok(())
            });
            (started, quit.join().unwrap())
        });
        assert_eq!(done, Ok(false));
        assert_eq!(cleaned, Ok(()));
        assert_eq!(finishes.load(Ordering::SeqCst), 1);

        // 3. Native quit after Session::start returned Ready but before connect took it
        //    finishes the Ready session and prevents connect from taking it.
        let gate = PromptGate::<&'static str, &'static str>::waiting("review");
        assert_eq!(gate.begin_choice(), Some("review"));
        assert_eq!(
            gate.complete_start(Ok(Some("ready-session")), |_| Err("unexpected")),
            Ok(true)
        );
        assert!(gate.mark_quit());
        assert!(gate.take_ready().is_none());
        let mut finished = false;
        assert_eq!(
            gate.abort_and_finish(
                |_| Err("unexpected"),
                |sess| {
                    assert_eq!(sess, "ready-session");
                    finished = true;
                    Ok(())
                }
            ),
            Ok(())
        );
        assert!(finished);

        // 4. Normal control: after handoff to connect, mark_quit and abort_and_finish are no-ops.
        let gate = PromptGate::<&'static str, &'static str>::waiting("review");
        assert_eq!(gate.begin_choice(), Some("review"));
        assert_eq!(
            gate.complete_start(Ok(Some("live-session")), |_| Err("unexpected")),
            Ok(true)
        );
        assert_eq!(gate.take_ready(), Some("live-session"));
        assert!(!gate.mark_quit());
        assert_eq!(
            gate.abort_and_finish(|_| Err("unexpected"), |_| Err("unexpected")),
            Ok(())
        );
    }
}
