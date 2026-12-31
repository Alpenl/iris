//! Six real windows in the devtools example. Each broken trial is followed by
//! a fresh window on the same frame schedule with only that fault removed.
#[path = "fault_oracle.rs"]
mod oracle;

use super::{MISSING_NAME, check_tree};
use crate::{Appearance, AppearanceSetting, Control::*, Gallery, application, kit};
use futures::{
    channel::oneshot,
    future::{self, Either},
};
use gpui::{
    AnyWindowHandle, App, AppContext, AsyncApp, QuitMode, Window, WindowBounds, WindowHandle,
    WindowOptions, px, size,
};
use oracle::{Evidence, Fault, SEED};
use std::{
    cell::Cell,
    io::Write,
    rc::Rc,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, &'static str>;
type Handle = WindowHandle<Gallery>;
const CLOSED: &str = "gallery closed during trial";

pub(crate) fn run() -> Result<()> {
    let complete = Rc::new(Cell::new(false));
    let finished = complete.clone();
    application()?
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx| {
            let appearance = kit::install_fonts(cx);
            cx.spawn(async move |cx| {
                match matrix(cx, appearance).await {
                    Ok(()) => finished.set(true),
                    Err(e) => eprintln!("iris-gallery-faults failed: {e}"),
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    complete
        .get()
        .then_some(())
        .ok_or("fault trials incomplete")
}

async fn matrix(cx: &AsyncApp, appearance: Appearance) -> Result<()> {
    let mut released = 0;
    for target in Fault::ALL {
        for injected in [Some(target), None] {
            let frames = target.frames();
            let evidence = trial(cx, appearance, frames, injected).await?;
            let Evidence {
                alive,
                releases,
                named,
                stale,
                fresh,
            } = evidence;
            println!(
                "iris-gallery-faults: seed={SEED:08x} target={target:?} frames={frames} live={} released={releases} named={} stale={stale} fresh={fresh}",
                u8::from(alive),
                u8::from(named)
            );
            evidence.verify(injected)?;
            released += 1;
        }
    }
    // AppKit can exit from quit() without returning to main.
    let mut out = std::io::stdout().lock();
    writeln!(out, "iris-gallery-faults: closed and released {released}")
        .and_then(|_| out.flush())
        .map_err(|_| "cannot report trial completion")
}

fn enable(view: &mut Gallery) -> Result<()> {
    if !view.sample.appearance.english() {
        view.sample.activate(Setting(AppearanceSetting::Language));
    }
    view.sample.activate(Account);
    view.sample.activate(Granted);
    if !view.sample.state(Submit).enabled() || view.sample.submissions != 0 {
        return Err("submit precondition failed");
    }
    Ok(())
}

async fn mount(cx: &AsyncApp, appearance: Appearance) -> Result<Handle> {
    let options = cx.update(|cx| WindowOptions {
        window_bounds: Some(WindowBounds::centered(None, size(px(824.), px(650.)), cx)),
        app_id: Some("io.github.alpenl.iris.next.gallery".into()),
        ..Default::default()
    });
    let handle = cx
        .open_window(options, move |_, cx| {
            cx.new(|cx| Gallery::new(appearance, cx))
        })
        .await
        .map_err(|_| "cannot open gallery")?;
    cx.update(|cx| {
        cx.activate(true);
        handle.update(cx, |view, window, cx| -> Result<()> {
            enable(view)?;
            view.focus(Submit, window, cx);
            Ok(())
        })
    })
    .map_err(|_| CLOSED)??;

    // Require an accessible, correctly named button BEFORE injecting a fault.
    let end = Instant::now() + Duration::from_secs(8);
    while Instant::now() < end {
        let ready = cx
            .update(|cx| {
                handle.update(cx, |view, window, _| -> Result<bool> {
                    window.refresh();
                    if !window.is_visible() {
                        return Ok(false);
                    }
                    #[cfg(target_os = "macos")]
                    if !super::ax::button_updated(window, Submit.id(), "Submit sample")? {
                        return Ok(false);
                    }
                    Ok(window.is_a11y_active()
                        && view.focused(window) == Some(Submit)
                        && check_tree(window, Submit).is_ok())
                })
            })
            .map_err(|_| CLOSED)??;
        if ready {
            return Ok(handle);
        }
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
    Err("no live accessibility tree with a focused submit button")
}

fn schedule(
    window: &mut Window,
    frames: u32,
    deliver: impl FnOnce(&mut Window, &mut App) + 'static,
) {
    window.on_next_frame(move |window, cx| {
        if frames == 1 {
            deliver(window, cx);
        } else {
            schedule(window, frames - 1, deliver);
        }
    });
    window.refresh();
}

async fn exercise(
    cx: &AsyncApp,
    handle: Handle,
    frames: u32,
    injected: Option<Fault>,
) -> Result<(bool, u32, u32)> {
    let (tx, rx) = oneshot::channel();
    cx.update(|cx| {
        handle.update(cx, |view, window, cx| {
            let old = view.action(Submit);
            let origin = view.handle(Submit).clone();
            let retained = origin.clone();
            let owner = cx.weak_entity();
            // Queue the real action while its original control is still mounted.
            schedule(window, frames, move |window, cx| {
                let result = owner.upgrade().ok_or(CLOSED).and_then(|root| {
                    root.update(cx, |view, cx| {
                        if view.sample.submissions != 0
                            || !view.sample.state(Submit).enabled()
                            || view.focused(window) != Some(Submit)
                            || !window.is_a11y_active()
                        {
                            return Err("replacement button is not ready");
                        }
                        let named = match check_tree(window, Submit) {
                            Ok(()) => true,
                            Err(MISSING_NAME) => false,
                            Err(e) => return Err(e),
                        };
                        // Keep the original focus token alive even on clean runs.
                        // A weak upgrade alone cannot protect against late delivery.
                        old(view, window, cx);
                        drop(retained);
                        let stale = view.sample.submissions;
                        let current = view.action(Submit);
                        current(view, window, cx);
                        let fresh = view
                            .sample
                            .submissions
                            .checked_sub(stale)
                            .ok_or("counter reset")?;
                        Ok((named, stale, fresh))
                    })
                });
                let _ = tx.send(result);
            });
            let reset = view.action(Reset);
            reset(view, window, cx);
            if view.handle(Submit) == &origin {
                return Err("reset did not replace the control");
            }
            enable(view)?;
            view.unnamed_submit = injected == Some(Fault::Name);
            if injected == Some(Fault::Callback) {
                // Reintroduce the old identity so the already queued action is
                // incorrectly accepted by the replacement control.
                let (_, token) = view
                    .controls
                    .iter_mut()
                    .find(|(id, _)| *id == Submit)
                    .ok_or("missing replacement control")?;
                *token = origin;
            }
            view.focus(Submit, window, cx);
            Ok(())
        })
    })
    .map_err(|_| CLOSED)??;
    let deadline = cx.background_executor().timer(Duration::from_secs(8));
    match future::select(rx, deadline).await {
        Either::Left((result, _)) => result.map_err(|_| "queued callback was discarded")?,
        Either::Right(_) => Err("queued callback missed its deadline"),
    }
}

async fn trial(
    cx: &AsyncApp,
    appearance: Appearance,
    frames: u32,
    injected: Option<Fault>,
) -> Result<Evidence> {
    let handle = mount(cx, appearance).await?;
    let root = cx.update(|cx| handle.entity(cx)).map_err(|_| CLOSED)?;
    let weak = root.downgrade();
    let releases = Rc::new(Cell::new(0_u8));
    let counter = releases.clone();
    let _release =
        cx.update(|cx| cx.observe_release(&root, move |_, _| counter.set(counter.get() + 1)));
    let held = (injected == Some(Fault::Entity)).then_some(root);
    let (named, stale, fresh) = exercise(cx, handle, frames, injected).await?;

    let id = AnyWindowHandle::from(handle).window_id();
    let closed = Rc::new(Cell::new(false));
    let observed = closed.clone();
    let _close = cx.update(|cx| {
        cx.on_window_closed(move |_, actual| {
            if actual == id {
                observed.set(true);
            }
        })
    });
    cx.update(|cx| handle.update(cx, |_, window, _| window.remove_window()))
        .map_err(|_| CLOSED)?;
    if !closed.get() || cx.update(|cx| handle.read(cx).is_ok()) {
        return Err("window closure unconfirmed");
    }
    let observed = Evidence {
        alive: weak.upgrade().is_some(),
        releases: releases.get(),
        named,
        stale,
        fresh,
    };
    // Flush release notifications after removing the one intentional owner.
    cx.update(|_| drop(held));
    if weak.upgrade().is_some() || releases.get() != 1 {
        return Err("entity survived cleanup or lacked exactly one release");
    }
    Ok(observed)
}
