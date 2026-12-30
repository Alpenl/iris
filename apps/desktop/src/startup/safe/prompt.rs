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
    App, AsyncApp, Context, FocusHandle, KeyDownEvent, Role, Window, WindowBounds, div, prelude::*,
    px, rgb, size,
};
use std::{cell::Cell, rc::Rc};

pub(super) enum Launch {
    Prepared(Box<Session>, SourceRoot),
    Prompt(Box<Review>, Offer),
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

    pub(super) fn open(
        self,
        cx: &mut App,
        outcome: Rc<Cell<Result<(), &'static str>>>,
        connect: impl FnOnce(&mut App, Session, SourceRoot) + 'static,
    ) {
        match self {
            Self::Prepared(session, source) => connect(cx, *session, source),
            Self::Prompt(review, offer) => {
                cx.spawn(async move |cx| {
                    let choice = ask(cx, offer).await;
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            let Some(start) = review.choose(choice.unwrap_or(Choice::Cancel))?
                            else {
                                return choice.map(|_| None);
                            };
                            let source = SourceRoot::capture(&start.scope);
                            Session::start(start)
                                .await
                                .map(|session| Some((session, source)))
                        })
                        .await;
                    match result {
                        Ok(Some((session, source))) => cx.update(|cx| connect(cx, session, source)),
                        stopped => {
                            outcome.set(stopped.map(|_| ()));
                            cx.update(|cx| cx.quit());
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

async fn ask(cx: &mut AsyncApp, offer: Offer) -> Result<Choice, &'static str> {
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
    Ok(answer.await.unwrap_or(Choice::Cancel))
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
}
