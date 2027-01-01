//! Included only by the AppKit development probe. Exercise the live player,
//! keyboard, pointer handlers and AX tree without inspecting the photo model.
#![cfg(feature = "devtools")]

use crate::{
    platform::{macos_probe as ax, macos_sample},
    ui::Desktop,
};
use ax::send_key;
use gpui::{
    App, Entity, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput,
    ScrollDelta, ScrollEvent, Window, point, px,
};
use iris_app::{LocalBatch, LocalInput, Phase};
use std::{
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, &'static str>;

pub(super) fn start(root: &Entity<Desktop>, window: &mut Window, file: PathBuf) {
    Trial {
        root: root.clone(),
        file,
        step: Step::Single,
        deadline: Instant::now() + Duration::from_secs(20),
        settle: 3,
        old_zoom: None,
        sample: None,
    }
    .schedule(window);
}

#[derive(Clone, Copy, Debug)]
enum Step {
    Single,
    Filmstrip,
    Batch,
    FocusWidth,
    Width,
    Drag,
    AxZoom,
    Zoom,
    Actual,
    FocusBottom,
    Bottom,
    Second,
    Stale,
    Back,
    Reset,
}

struct Trial {
    root: Entity<Desktop>,
    file: PathBuf,
    step: Step,
    deadline: Instant,
    settle: u8,
    old_zoom: Option<ax::Button>,
    sample: Option<mpsc::Receiver<Result<macos_sample::Colors>>>,
}

impl Trial {
    fn schedule(mut self, window: &mut Window) {
        window.on_next_frame(move |window, cx| {
            match self.advance(window, cx) {
                Ok(false) => return self.schedule(window),
                Ok(true) => {}
                Err(error) => eprintln!("iris-probe failed: photo {:?}: {error}", self.step),
            }
            self.root
                .update(cx, |view, cx| view.request_close(window, cx));
        });
    }

    fn capture(&mut self, window: &Window) -> Result<bool> {
        let Some(rx) = &self.sample else {
            self.sample = Some(macos_sample::sample(window)?);
            return Ok(false);
        };
        let [center, top, bottom] = match rx.try_recv() {
            Ok(colors) => colors?,
            Err(mpsc::TryRecvError::Empty) => return Ok(false),
            Err(mpsc::TryRecvError::Disconnected) => return Err("window sample interrupted"),
        };
        self.sample = None;
        let name = format!("{:?}", self.step).to_ascii_lowercase();
        let [r, g, b] = top;
        let [u, v, w] = center;
        let [x, y, z] = bottom;
        println!("iris-probe: photo {name} {r} {g} {b} {u} {v} {w} {x} {y} {z}");
        Ok(true)
    }

    fn check_scale(&self, window: &Window) -> Result<()> {
        let screen = window.viewport_size();
        let width = f64::from(f32::from(screen.width));
        let height = f64::from(f32::from(screen.height));
        let scale = f64::from(window.scale_factor());
        let ratio = match self.step {
            Step::Filmstrip => (height - 68. - 60.) / 2400. * scale,
            Step::Single | Step::Batch | Step::Reset => (height - 68.) / 2400. * scale,
            Step::Actual => 1.,
            Step::AxZoom => width / 480. * scale * 2f64.powf(0.25),
            Step::Zoom => width / 480. * scale * 2.,
            _ => width / 480. * scale,
        };
        let expected = format!("缩放比例 {:.0}%", ratio * 100.);
        if !ax::named(window, "photo-scale", "AXGroup", Some(&expected))? {
            return Err("missing zoom status");
        }
        Ok(())
    }

    fn step_queue(&self, key: &str, row: usize, window: &mut Window, cx: &mut App) -> Result<()> {
        send_key(key, window, cx)?;
        let view = self.root.read(cx);
        if view.player.phase() != Phase::Opening
            || view.player.queue_target() != Some(row)
            || view.video.has_frame()
        {
            return Err("wrong queue target or stale image during open");
        }
        Ok(())
    }

    fn advance(&mut self, window: &mut Window, cx: &mut App) -> Result<bool> {
        use Step::*;
        if Instant::now() >= self.deadline {
            return Err("photo trial timed out");
        }
        if matches!(self.step, Single) {
            let home = std::env::temp_dir();
            if !home
                .file_name()
                .is_some_and(|name| name.as_encoded_bytes().starts_with(b"iris-photo-"))
                || self.file != home.join("photo-a.png")
            {
                return Err("wrong synthetic photo directory");
            }
        }
        let view = self.root.read(cx);
        if !window.is_visible() || view.player.phase() == Phase::Opening {
            self.settle = 3;
            return Ok(false);
        }
        let row = usize::from(matches!(self.step, Second | Stale | Reset));
        if view.player.phase() != Phase::Paused
            || !view.player.state().still_image
            || view.player.queue_row() != Some(row)
            || view.video.image().is_none()
            || view.command_failed
            || view.toggles != 0
        {
            return Err("unexpected photo, playback state or activation");
        }
        // A paint installs keyboard actions for the newly focused button.
        // Never resend an input while AX or the compositor is catching up.
        if self.settle > 0 {
            self.settle -= 1;
            return Ok(false);
        }
        if !ax::inspect(window, "photo-in", Some("放大"))? {
            window.refresh();
            return Ok(false);
        }
        if !ax::named(
            window,
            "photo-width",
            "AXCheckBox",
            Some("适应宽度，从顶部阅读"),
        )? || !ax::named(
            window,
            "photo-image",
            "AXImage",
            Some("图片，480 × 2400 像素"),
        )? || ax::inspect(window, "transport", None)?
        {
            return Err("incorrect photo controls");
        }
        if !matches!(self.step, FocusWidth | FocusBottom) {
            self.check_scale(window)?;
            if !matches!(self.step, AxZoom | Filmstrip) && !self.capture(window)? {
                return Ok(false);
            }
        }
        self.step = match self.step {
            Single => {
                let batch = LocalBatch::route([
                    LocalInput::File(self.file.clone()),
                    LocalInput::File(self.file.with_file_name("photo-b.png")),
                ]);
                self.root
                    .update(cx, |view, cx| view.accept_inputs(batch, window, cx));
                Filmstrip
            }
            Filmstrip => {
                if !ax::named(window, "photo-filmstrip", "AXList", Some("胶片条"))? {
                    return Err("missing default filmstrip");
                }
                send_key("f6", window, cx)?;
                send_key("escape", window, cx)?;
                Batch
            }
            Batch | Actual => {
                if ax::named(window, "photo-filmstrip", "AXList", None)? {
                    return Err("filmstrip still visible after Escape");
                }
                send_key("escape", window, cx)?;
                // Smaller, larger, fit, actual, fit width.
                for _ in 0..5 {
                    send_key("tab", window, cx)?;
                }
                if matches!(self.step, Batch) {
                    FocusWidth
                } else {
                    FocusBottom
                }
            }
            FocusWidth => {
                send_key("space", window, cx)?;
                Width
            }
            Width => {
                drag(window, cx);
                Drag
            }
            Drag => {
                let zoom = ax::button(window, "photo-in")?.ok_or("missing zoom button")?;
                if !zoom.perform_press() {
                    return Err("native zoom rejected");
                }
                self.old_zoom = Some(zoom);
                AxZoom
            }
            AxZoom => {
                // One native AX press plus three keyboard quarter stops.
                for _ in 0..3 {
                    send_key("=", window, cx)?;
                }
                Zoom
            }
            Zoom => {
                send_key("alt-i", window, cx)?;
                Actual
            }
            FocusBottom => {
                send_key("space", window, cx)?;
                send_key("escape", window, cx)?;
                let position = point(px(480.), px(315.));
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position,
                        ..Default::default()
                    }),
                    cx,
                );
                window.dispatch_event(
                    PlatformInput::Scroll(ScrollEvent {
                        position,
                        delta: ScrollDelta::Pixels(point(px(0.), px(-10000.))),
                        ..Default::default()
                    }),
                    cx,
                );
                Bottom
            }
            Bottom => {
                send_key("k", window, cx)?;
                self.step_queue("space", 1, window, cx)?;
                Second
            }
            Second => {
                if self
                    .old_zoom
                    .take()
                    .ok_or("missing retained button")?
                    .perform_press()
                {
                    return Err("retired AX zoom reached the second image");
                }
                Stale
            }
            Stale => {
                self.step_queue("left", 0, window, cx)?;
                Back
            }
            Back => {
                send_key("k", window, cx)?;
                self.step_queue("right", 1, window, cx)?;
                self.step_queue("pageup", 0, window, cx)?;
                self.step_queue("pagedown", 1, window, cx)?;
                Reset
            }
            Reset => return Ok(true),
        };
        self.settle = 3;
        Ok(false)
    }
}

fn drag(window: &mut Window, cx: &mut App) {
    let start = point(px(480.), px(443.));
    let end = point(px(480.), px(187.));
    for event in [
        PlatformInput::MouseDown(MouseDownEvent {
            position: start,
            button: MouseButton::Left,
            click_count: 1,
            ..Default::default()
        }),
        PlatformInput::MouseMove(MouseMoveEvent {
            position: end,
            pressed_button: Some(MouseButton::Left),
            ..Default::default()
        }),
        PlatformInput::MouseUp(MouseUpEvent {
            position: end,
            button: MouseButton::Left,
            click_count: 1,
            ..Default::default()
        }),
    ] {
        window.dispatch_event(event, cx);
    }
}
