//! Development-only real-window regression. The driver supplies one synthetic
//! file. Notes use an isolated profile and the desktop's panel commands.
use super::{Desktop, Windows};
use crate::{platform, ui::notes::NotesWindow};
use futures::{FutureExt, channel::oneshot};
use gpui::{AnyWindowHandle, App, AsyncApp, Entity, WeakEntity, Window, WindowHandle};
use iris_app::Phase;
use iris_base::rt::{ThreadRole, live_threads};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

type Handle = WindowHandle<Desktop>;
type Result<T> = std::result::Result<T, &'static str>;
const CLOSED: &str = "window closed too early";

#[cfg(feature = "leak-check")]
mod faults;

pub(super) fn requested() -> bool {
    platform::simulate("two-windows")
        || (cfg!(feature = "leak-check") && platform::simulate("two-windows-faults"))
}

pub(super) fn start(root: &Entity<Desktop>, window: &mut Window, cx: &mut App, file: PathBuf) {
    let first = window.window_handle().downcast::<Desktop>().unwrap();
    let owner = root.downgrade();
    cx.spawn(async move |cx| {
        if let Err(error) = run(first, owner, file, cx).await {
            eprintln!("iris-probe failed: {error}");
            cx.update(|cx| {
                for handle in cx.windows() {
                    if let Some(handle) = handle.downcast::<Desktop>() {
                        let _ = handle.update(cx, Desktop::request_close);
                    }
                }
            });
        }
    })
    .detach();
}

async fn wait<T>(cx: &AsyncApp, mut check: impl FnMut(&mut App) -> Result<Option<T>>) -> Result<T> {
    let until = Instant::now() + Duration::from_secs(8);
    while Instant::now() < until {
        if let Some(value) = cx.update(&mut check)? {
            return Ok(value);
        }
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
    Err("window trial timed out")
}

pub(super) async fn note_roundtrip(handle: Handle, restart: bool, cx: &AsyncApp) -> Result<()> {
    cx.update(|cx| {
        handle
            .update(cx, |view, window, cx| {
                if !view.is_dev_profile(cx) || !view.notes_available() || view.notes.docked() {
                    return Err("expected a fresh isolated notes fixture");
                }
                view.open_notes(window, cx);
                Ok(())
            })
            .map_err(|_| CLOSED)?
    })?;
    wait(cx, |cx| {
        handle
            .update(cx, |view, window, cx| {
                (view.notes_focused(window, cx)
                    && view.notes.followed()
                    && view.player.phase() == Phase::Playing
                    && view.player.state().position >= Duration::from_secs(1))
                .then_some(())
            })
            .map_err(|_| CLOSED)
    })
    .await?;
    if !restart {
        cx.update(|cx| press(handle, "alt-t", cx))?;
    }
    let moment = wait(cx, |cx| {
        let view = handle.read(cx).map_err(|_| CLOSED)?;
        Ok(match view.notes.moments() {
            [at] if !at.is_zero() => Some(*at),
            [] => None,
            _ => return Err("expected one nonzero note time"),
        })
    })
    .await?;
    if restart {
        println!("iris-probe: restored note time {} ms", moment.as_millis());
        return Ok(());
    }
    cx.update(|cx| handle.update(cx, |_, _, cx| Desktop::pop_out_notes(cx)))
        .map_err(|_| CLOSED)?;
    wait(cx, |cx| {
        let view = handle.read(cx).map_err(|_| CLOSED)?;
        Ok((!view.notes.docked()
            && Desktop::notes_apart(cx)
            && view.notes.moments() == [moment]
            && cx
                .windows()
                .iter()
                .any(|window| window.downcast::<NotesWindow>().is_some()))
        .then_some(()))
    })
    .await?;
    cx.update(|cx| handle.update(cx, Desktop::bring_notes))
        .map_err(|_| CLOSED)?;
    wait(cx, |cx| {
        handle
            .update(cx, |view, window, cx| {
                (view.notes.docked()
                    && view.notes_focused(window, cx)
                    && !Desktop::notes_apart(cx)
                    && view.notes.moments() == [moment])
                .then_some(())
            })
            .map_err(|_| CLOSED)
    })
    .await?;
    println!(
        "iris-probe: note time {} ms returned to column",
        moment.as_millis()
    );
    Ok(())
}

fn press(handle: Handle, name: &str, cx: &mut App) -> Result<()> {
    // Dispatch outside the Desktop update, since the event listener borrows it.
    AnyWindowHandle::from(handle)
        .update(cx, |_, window, cx| platform::probe_key(name, window, cx))
        .map_err(|_| CLOSED)?
}

async fn new_peer(source: Handle, cx: &AsyncApp) -> Result<Handle> {
    wait(cx, |cx| {
        let mut peers = cx
            .windows()
            .into_iter()
            .filter_map(|w| w.downcast::<Desktop>())
            .filter(|h| *h != source);
        let peer = peers.next();
        if peers.next().is_some() {
            return Err("one command created multiple windows");
        }
        Ok(peer)
    })
    .await
}

fn clock(handle: Handle, cx: &App) -> Result<(Phase, Duration, u32)> {
    let view = handle.read(cx).map_err(|_| CLOSED)?;
    if view.command_failed || view.player.phase() == Phase::Failed {
        return Err("window playback or command failed");
    }
    Ok((
        view.player.phase(),
        view.player.state().position,
        view.toggles,
    ))
}

async fn run(
    first: Handle,
    owner: WeakEntity<Desktop>,
    file: PathBuf,
    cx: &AsyncApp,
) -> Result<()> {
    let start = wait(cx, |cx| {
        let (phase, at, _) = clock(first, cx)?;
        if phase != Phase::Playing || at < Duration::from_millis(200) {
            return Ok(None);
        }
        let ready = first
            .update(cx, |_, window, cx| platform::probe_display(window, cx))
            .map_err(|_| CLOSED)??;
        Ok(ready.then_some(at))
    })
    .await?;
    #[cfg(feature = "leak-check")]
    if platform::simulate("two-windows-faults") {
        faults::replay(first.window_id().as_u64(), cx).await?;
    }
    cx.update(|cx| {
        press(first, "tab", cx)?;
        press(first, "secondary-n", cx)
    })?;
    let second = new_peer(first, cx).await?;
    cx.update(|cx| {
        let a = first.read(cx).map_err(|_| CLOSED)?;
        let b = second.read(cx).map_err(|_| CLOSED)?;
        if a.profile.is_some()
            || b.profile.is_some()
            || a.history.is_some()
            || b.history.is_some()
            || a.plugin_center == b.plugin_center
            || live_threads(ThreadRole::ProfileWriter) != 0
        {
            return Err("probe windows inherited ordinary profile services");
        }
        if !first
            .update(cx, |view, w, _| view.toggle_focus.is_focused(w))
            .map_err(|_| CLOSED)?
        {
            return Err("source focus was stolen");
        }
        second
            .update(cx, |view, w, cx| {
                if view.player.phase() != Phase::Empty || !view.focus.is_focused(w) {
                    return Err("new window inherited playback or lost keyboard focus");
                }
                println!("iris-probe: new window focused");
                view.accept_inputs(
                    iris_app::LocalBatch::route([iris_app::LocalInput::File(file)]),
                    w,
                    cx,
                );
                Ok(())
            })
            .map_err(|_| CLOSED)?
    })?;
    let (before_pause, second_start) = wait(cx, |cx| {
        let (a, at, _) = clock(first, cx)?;
        let (b, bt, _) = clock(second, cx)?;
        Ok((a == Phase::Playing
            && b == Phase::Playing
            && at > start
            && !bt.is_zero()
            && live_threads(ThreadRole::MpvEventPump) == 2)
            .then_some((at, bt)))
    })
    .await?;
    println!("iris-probe: both clocks advanced");
    cx.update(|cx| press(second, "space", cx))?;
    wait(cx, |cx| {
        let (a, at, first_toggles) = clock(first, cx)?;
        let (b, _, second_toggles) = clock(second, cx)?;
        Ok((a == Phase::Playing
            && at > before_pause
            && first_toggles == 0
            && b == Phase::Paused
            && second_toggles == 1)
            .then_some(()))
    })
    .await?;
    println!("iris-probe: second paused alone");
    cx.update(|cx| press(second, "space", cx))?;
    let before_close = wait(cx, |cx| {
        let (phase, position, toggles) = clock(second, cx)?;
        Ok(
            (phase == Phase::Playing && position > second_start && toggles == 2)
                .then_some(position),
        )
    })
    .await?;

    // Hold the first join until the other clock really advances. A timed delay
    // can pass without ever exercising both states at the same time.
    let (release, barrier) = oneshot::channel();
    cx.update(|cx| {
        first
            .update(cx, |view, _, cx| {
                view.retiring = Some(
                    cx.background_executor()
                        .spawn(async move { barrier.await.map_err(|_| iris_media::Error::Worker) })
                        .shared(),
                );
            })
            .map_err(|_| CLOSED)?;
        press(first, "secondary-w", cx)
    })?;
    wait(cx, |cx| {
        let (phase, position, _) = clock(second, cx)?;
        Ok((clock(first, cx)?.0 == Phase::Closed
            && phase == Phase::Playing
            && position > before_close)
            .then_some(()))
    })
    .await?;
    println!("iris-probe: second advanced during first close");
    release.send(()).map_err(|_| "first worker was detached")?;
    let after_close = wait(cx, |cx| {
        Ok((owner.upgrade().is_none()
            && first.read(cx).is_err()
            && live_threads(ThreadRole::MpvEventPump) == 1)
            .then_some(clock(second, cx)?.1))
    })
    .await?;
    if cx.update(|cx| press(first, "space", cx)).is_ok() {
        return Err("a stale key reached a closed window");
    }
    wait(cx, |cx| {
        let (phase, position, toggles) = clock(second, cx)?;
        Ok((phase == Phase::Playing && position > after_close && toggles == 2).then_some(()))
    })
    .await?;
    println!("iris-probe: first released, second advanced");
    // GPUI installs keyboard activation during the focused button's paint.
    let (painted, next_frame) = oneshot::channel();
    cx.update(|cx| {
        // Reverse traversal starts with the pin where the title bar has one,
        // then the switch of the column and the menu.
        press(second, "shift-tab", cx)?;
        let (reached, pin) = second
            .update(cx, |view, window, _| {
                let end = view.titlebar_end(window);
                (end.is_focused(window), end != &view.tools.trigger)
            })
            .map_err(|_| CLOSED)?;
        if !reached {
            return Err("title bar not reachable by keyboard");
        }
        if pin {
            press(second, "shift-tab", cx)?;
        }
        second
            .update(cx, |view, window, _| {
                if !view.tools.trigger.is_focused(window) {
                    return Err("column not reachable by keyboard");
                }
                window.on_next_frame(move |_, _| {
                    let _ = painted.send(());
                });
                Ok(())
            })
            .map_err(|_| CLOSED)?
    })?;
    next_frame.await.map_err(|_| CLOSED)?;
    cx.update(|cx| press(second, "space", cx))?;
    wait(cx, |cx| {
        second
            .update(cx, |view, window, _| {
                (view.directory_open() && view.gallery.focused(window)).then_some(())
            })
            .map_err(|_| CLOSED)
    })
    .await?;
    cx.update(|cx| press(second, "escape", cx))?;
    wait(cx, |cx| {
        second
            .update(cx, |view, window, _| {
                (!view.directory_open() && view.tools.trigger.is_focused(window)).then_some(())
            })
            .map_err(|_| CLOSED)
    })
    .await?;
    cx.update(|cx| press(second, "secondary-n", cx))?;
    let third = new_peer(second, cx).await?;
    cx.update(|cx| {
        if clock(second, cx)?.2 != 2 || clock(third, cx)?.0 != Phase::Empty {
            return Err("gallery button also toggled playback");
        }
        press(third, "secondary-q", cx)?;
        if !cx.global::<Windows>().quitting
            || clock(second, cx)?.0 != Phase::Closed
            || clock(third, cx)?.0 != Phase::Closed
        {
            return Err("application quit did not revoke both windows");
        }
        println!("iris-probe: quit both windows");
        Ok(())
    })
}
