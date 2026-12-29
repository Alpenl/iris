//! Linux and Windows development smoke test. Observe decoded frames before
//! composition. Physical input and screen readers require separate checks.
use crate::ui::Desktop;
use gpui::{App, Entity, KeyUpEvent, Keystroke, PlatformInput, Window};
use iris_app::Phase;
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

pub(crate) fn start(root: &Entity<Desktop>, window: &mut Window, _: &mut App, _: PathBuf) {
    Trial {
        root: root.clone(),
        stage: Stage::Red,
        until: Instant::now() + Duration::from_secs(20),
    }
    .schedule(window);
}

enum Stage {
    Red,
    Pausing,
    Blue,
    Open,
    Toggle,
    Editor(Instant),
    Return,
    Resuming(Duration),
}

struct Trial {
    root: Entity<Desktop>,
    stage: Stage,
    until: Instant,
}

impl Trial {
    fn schedule(mut self, window: &mut Window) {
        window.on_next_frame(move |window, cx| {
            match self.advance(window, cx) {
                Ok(false) => return self.schedule(window),
                Ok(true) => {}
                Err(error) => eprintln!("iris-probe failed: {error}"),
            }
            self.root
                .update(cx, |view, cx| view.request_close(window, cx));
        });
    }

    fn advance(&mut self, window: &mut Window, cx: &mut App) -> Result<bool, &'static str> {
        let view = self.root.read(cx);
        if view.command_failed {
            return Err("a playback command was not accepted");
        }
        let state = view.player.state();
        let phase = view.player.phase();
        if phase == Phase::Failed || Instant::now() > self.until {
            return Err("native playback failed or timed out");
        }
        if !window.is_visible() || window.display(cx).is_none() {
            return Ok(false);
        }
        match self.stage {
            Stage::Red
                if phase == Phase::Playing && state.position > Duration::from_millis(200) =>
            {
                // The playback clock can start before the first image reaches the UI.
                let Some([r, g, b]) = rgb(view) else {
                    return Ok(false);
                };
                #[cfg(target_os = "linux")]
                let session = match cx.compositor_name() {
                    "X11" => "linux-x11",
                    "Wayland" => "linux-wayland",
                    _ => return Err("no native Linux compositor"),
                };
                #[cfg(target_os = "windows")]
                let session = "windows";
                let specs = window.gpu_specs().ok_or("no graphics device")?;
                let device = if specs.is_software_emulated {
                    "software"
                } else {
                    "hardware"
                };
                println!("iris-probe: backend {session} {device}");
                println!("iris-probe: red frame {r} {g} {b}");
                press("space", window, cx)?;
                self.stage = Stage::Pausing;
            }
            Stage::Pausing if phase == Phase::Paused => {
                if view.toggles != 1 {
                    return Err("pause did not fire exactly once");
                }
                println!("iris-probe: paused once");
                press("right", window, cx)?;
                self.stage = Stage::Blue;
            }
            Stage::Blue if phase == Phase::Paused && state.position >= Duration::from_secs(5) => {
                let Some([r, g, b]) = rgb(view) else {
                    return Ok(false);
                };
                if b < 175 {
                    // An acknowledged seek can arrive before the next video frame.
                    return Ok(false);
                }
                println!("iris-probe: blue frame {r} {g} {b}");
                let focus = view.focus.clone();
                window.focus(&focus, cx);
                press("tab", window, cx)?;
                self.stage = Stage::Open;
            }
            Stage::Open => {
                if !view.open_focus.is_focused(window) {
                    return Err("missing open button focus");
                }
                press("tab", window, cx)?;
                self.stage = Stage::Toggle;
            }
            Stage::Toggle => {
                if !view.toggle_focus.is_focused(window) {
                    return Err("missing play button focus");
                }
                press("ctrl-g", window, cx)?;
                self.stage = Stage::Editor(Instant::now());
            }
            Stage::Editor(opened) => {
                let field = view
                    .active_input(cx)
                    .filter(|field| field.focus.is_focused(window))
                    .ok_or("missing time field focus")?;
                // Wait for GPUI to ask the installed handler. Querying it here
                // would hide a missing IME notification.
                if !field.caret_queried {
                    if opened.elapsed() >= Duration::from_secs(3) {
                        return Err("no time field caret query after layout");
                    }
                    return Ok(false);
                }
                println!("iris-probe: time field caret queried");
                press("escape", window, cx)?;
                self.stage = Stage::Return;
            }
            Stage::Return => {
                if !view.toggle_focus.is_focused(window)
                    || view.active_input(cx).is_some()
                    || view.toggles != 1
                    || phase != Phase::Paused
                {
                    return Err("cancel lost focus or changed playback");
                }
                println!("iris-probe: keyboard focus restored");
                press("space", window, cx)?;
                self.stage = Stage::Resuming(state.position);
            }
            Stage::Resuming(at)
                if phase == Phase::Playing && state.position > at + Duration::from_millis(100) =>
            {
                if view.toggles != 2 {
                    return Err("resume did not fire exactly once");
                }
                println!("iris-probe: resumed once");
                return Ok(true);
            }
            _ => {}
        }
        Ok(false)
    }
}

fn rgb(view: &Desktop) -> Option<[u8; 3]> {
    let image = view.video.image()?;
    let size = image.size(0);
    let width = usize::try_from(size.width.0).ok()?;
    let height = usize::try_from(size.height.0).ok()?;
    let bgra = image.as_bytes(0)?;
    let index = ((height / 2) * width + width / 2) * 4;
    let [b, g, r, _]: [u8; 4] = bgra.get(index..index + 4)?.try_into().ok()?;
    Some([r, g, b])
}

fn press(name: &str, window: &mut Window, cx: &mut App) -> Result<(), &'static str> {
    let key =
        Keystroke::parse_with_os(name, cx.platform_info().os).map_err(|_| "invalid test key")?;
    window.dispatch_keystroke(key.clone(), cx);
    window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke: key }), cx);
    Ok(())
}
