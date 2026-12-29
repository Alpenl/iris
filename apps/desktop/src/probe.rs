//! Explicit macOS development probe. The external driver supplies synthetic media
//! and treats missing or repeated events, diagnostics and a stalled exit as failure.
use crate::{
    platform::{macos_probe, macos_sample},
    ui::Desktop,
};
use futures::FutureExt;
use gpui::{App, Entity, KeyDownEvent, KeyUpEvent, Keystroke, PlatformInput, Window, px, size};
use iris_app::{Action, Phase};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, &'static str>;

pub(crate) fn start(root: &Entity<Desktop>, window: &mut Window, _: &mut App) {
    println!("iris-probe: created");
    Probe {
        root: root.clone(),
        stage: Stage::Red,
        tick: 0,
        deadline: Instant::now() + Duration::from_secs(14),
        sample: None,
    }
    .schedule(window);
}

enum Stage {
    Red,
    NativeButton,
    Pausing,
    Paused(Duration, Instant),
    Volume,
    Blue,
    OpenFocus,
    PlayFocus,
    Resumed,
}

struct Probe {
    root: Entity<Desktop>,
    stage: Stage,
    deadline: Instant,
    tick: usize,
    sample: Option<mpsc::Receiver<Result<[u8; 3]>>>,
}

impl Probe {
    fn schedule(mut self, window: &mut Window) {
        window.on_next_frame(move |window, cx| match self.advance(window, cx) {
            Ok(false) => self.schedule(window),
            Ok(true) => self.root.update(cx, |view, cx| {
                let delay = cx.background_executor().timer(Duration::from_millis(325));
                let previous = view.retiring.take();
                view.retiring = Some(
                    cx.background_executor()
                        .spawn(async move {
                            if let Some(task) = previous {
                                task.await?;
                            }
                            delay.await;
                            println!("iris-probe: delayed release");
                            Ok(())
                        })
                        .shared(),
                );
                view.request_close(window, cx);
            }),
            Err(error) => {
                eprintln!("iris-probe failed: {error}");
                self.root
                    .update(cx, |view, cx| view.request_close(window, cx));
            }
        });
    }

    fn color(&mut self, window: &Window) -> Result<Option<[u8; 3]>> {
        if !window.is_visible() {
            return Ok(None);
        }
        if self.sample.is_none() {
            self.sample = Some(macos_sample::sample(window)?);
        }
        let Some(rx) = self.sample.as_ref() else {
            return Err("no window sampler");
        };
        match rx.try_recv() {
            Ok(value) => {
                self.sample = None;
                value.map(Some)
            }
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(_) => Err("window sample interrupted"),
        }
    }

    fn advance(&mut self, window: &mut Window, cx: &mut App) -> Result<bool> {
        let view = self.root.read(cx);
        let phase = view.player.phase();
        let state = view.player.state();
        self.tick += 1;
        if self.tick == 1 || self.tick.is_multiple_of(120) {
            println!(
                "iris-probe: tick {} {phase:?} {} {} visible={} ax={}",
                self.tick,
                state.position.as_millis(),
                view.frame.is_some(),
                window.is_visible(),
                window.is_a11y_active()
            );
        }
        if phase == Phase::Failed {
            return Err("media load failed");
        }
        if Instant::now() >= self.deadline {
            return Err("no progress before deadline");
        }
        match self.stage {
            Stage::Red
                if phase == Phase::Playing
                    && view.frame.is_some()
                    && state.position >= Duration::from_millis(100) =>
            {
                if let Some([r, g, b]) = self.color(window)? {
                    if r < 175 || g > 80 || b > 80 {
                        return Err("expected red in composited window");
                    }
                    println!("iris-probe: red {r} {g} {b}");
                    self.stage = Stage::NativeButton;
                }
            }
            Stage::NativeButton => {
                if macos_probe::inspect(window, "transport")? {
                    if !macos_probe::press(window, "transport")? {
                        return Err("native press not delivered");
                    }
                    self.stage = Stage::Pausing;
                    println!("iris-probe: AXButton pressed");
                } else {
                    window.refresh();
                }
            }
            Stage::Pausing if phase == Phase::Paused => {
                self.stage = Stage::Paused(state.position, Instant::now());
            }
            Stage::Paused(position, at) if at.elapsed() >= Duration::from_millis(250) => {
                if phase != Phase::Paused
                    || state.position.abs_diff(position) > Duration::from_millis(100)
                    || view.toggles != 1
                {
                    return Err("pause moved or was invoked twice");
                }
                println!("iris-probe: paused once");
                self.root
                    .update(cx, |view, cx| view.perform(Action::Volume(37), cx));
                self.stage = Stage::Volume;
            }
            Stage::Volume if state.volume == 37 => {
                println!("iris-probe: volume 37");
                window.resize(size(px(720.), px(480.)));
                self.root.update(cx, |view, cx| {
                    view.perform(Action::Seek(Duration::from_secs(6)), cx)
                });
                self.stage = Stage::Blue;
            }
            Stage::Blue
                if phase == Phase::Paused
                    && state.position >= Duration::from_millis(5900)
                    && window.bounds().size.width <= px(725.) =>
            {
                if let Some([r, g, b]) = self.color(window)? {
                    if b < 175 || r > 80 || g > 80 {
                        // The playback clock can acknowledge the seek before the new
                        // frame reaches the compositor. Poll the actual window again.
                        return Ok(false);
                    }
                    println!("iris-probe: blue {r} {g} {b}");
                    let focus = self.root.read(cx).focus.clone();
                    window.focus(&focus, cx);
                    send_key("tab", window, cx)?;
                    self.stage = Stage::OpenFocus;
                }
            }
            Stage::OpenFocus => {
                if !view.open_focus.is_focused(window) {
                    return Err("Tab missed open");
                }
                send_key("tab", window, cx)?;
                self.stage = Stage::PlayFocus;
            }
            Stage::PlayFocus => {
                if !view.toggle_focus.is_focused(window) {
                    return Err("Tab missed play");
                }
                send_key("space", window, cx)?;
                self.stage = Stage::Resumed;
            }
            Stage::Resumed
                if phase == Phase::Playing && state.position > Duration::from_millis(6250) =>
            {
                if view.toggles != 2 {
                    return Err("Space was invoked more than once");
                }
                println!("iris-probe: keyboard resumed once");
                return Ok(true);
            }
            _ => {}
        }
        Ok(false)
    }
}

fn send_key(name: &str, window: &mut Window, cx: &mut App) -> Result<()> {
    let key =
        Keystroke::parse_with_os(name, cx.platform_info().os).map_err(|_| "invalid test key")?;
    window.dispatch_event(
        PlatformInput::KeyDown(KeyDownEvent {
            keystroke: key.clone(),
            is_held: false,
            prefer_character_input: false,
        }),
        cx,
    );
    window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke: key }), cx);
    Ok(())
}
