//! Explicit macOS development probe. The external driver supplies synthetic media
//! and treats missing or repeated events, diagnostics and a stalled exit as failure.
use crate::{
    platform::{macos_input, macos_probe, macos_sample, simulate},
    ui::Desktop,
};
use futures::FutureExt;
use gpui::{App, Context, Entity, Window, px, size};
use iris_app::{Action, Phase};
use macos_input::Slider;
use macos_probe::send_key;
use std::{
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};

#[path = "ui/photo/probe.rs"]
mod photo;

type Result<T> = std::result::Result<T, &'static str>;

fn read_slider(
    window: &Window,
    id: &'static str,
    title: &'static str,
    value: f64,
    maximum: f64,
) -> Result<bool> {
    macos_input::slider(window, id, title, Slider::Read { value, maximum })
}

fn orientation([r, g, b]: [u8; 3], [r2, g2, b2]: [u8; 3]) {
    println!("iris-probe: orientation {r} {g} {b} {r2} {g2} {b2}");
}

fn record_output(view: &Desktop) {
    println!(
        "iris-probe: output {}",
        if view.video.image().is_some() {
            "software"
        } else {
            "iosurface"
        }
    );
}

fn press_slider(window: &mut Window, cx: &mut App, from_time: bool) -> Result<()> {
    use gpui::{MouseButton, MouseDownEvent, PlatformInput};
    if !window.is_window_active() {
        return Err("probe window lost activation before slider press");
    }
    let start = if from_time {
        macos_input::slider_point(window, "position", "播放进度", 0.63)?
    } else {
        macos_input::slider_point(window, "volume", "音量", 0.18)?
    };
    let press = window.dispatch_event(
        PlatformInput::MouseDown(MouseDownEvent {
            position: start,
            button: MouseButton::Left,
            click_count: 1,
            ..Default::default()
        }),
        cx,
    );
    if press.propagate {
        return Err("slider did not accept the press");
    }
    Ok(())
}

fn release_over_volume(window: &mut Window, cx: &mut App) -> Result<()> {
    use gpui::{MouseButton, MouseMoveEvent, MouseUpEvent, PlatformInput};
    if !window.is_window_active() {
        return Err("probe window lost activation before slider release");
    }
    let end = macos_input::slider_point(window, "volume", "音量", 0.75)?;
    window.dispatch_event(
        PlatformInput::MouseMove(MouseMoveEvent {
            position: end,
            pressed_button: Some(MouseButton::Left),
            ..Default::default()
        }),
        cx,
    );
    window.dispatch_event(
        PlatformInput::MouseUp(MouseUpEvent {
            position: end,
            button: MouseButton::Left,
            click_count: 1,
            ..Default::default()
        }),
        cx,
    );
    Ok(())
}

// AppKit stops the display link when the window is covered. A deadline
// checked only by the next frame can never close an occluded player. Dropping
// this task on the last observed frame cancels the timeout before teardown.
fn close_on_timeout(
    root: &Entity<Desktop>,
    window: &Window,
    cx: &App,
    limit: Duration,
) -> gpui::Task<()> {
    let root = root.downgrade();
    let elapsed = cx.background_executor().timer(limit);
    window.spawn(cx, async move |cx| {
        elapsed.await;
        let _ = root.update_in(cx, |view, window, cx| {
            eprintln!(
                "iris-probe failed: frame deadline, visible={} active={} phase={:?}",
                window.is_visible(),
                window.is_window_active(),
                view.player.phase(),
            );
            view.request_close(window, cx);
        });
    })
}

pub(crate) fn start(root: &Entity<Desktop>, window: &mut Window, cx: &mut App, file: PathBuf) {
    if simulate("photo") {
        return photo::start(root, window, cx, file);
    }
    println!("iris-probe: created");
    Probe {
        root: root.clone(),
        stage: Stage::Red,
        file,
        tick: 0,
        _deadline: close_on_timeout(root, window, cx, Duration::from_secs(14)),
        sample: None,
        input: None,
        old_cancel: None,
    }
    .schedule(window);
}

enum Stage {
    Red,
    NativeButton,
    Pausing,
    Paused(Duration, Instant),
    VolumeDrag,
    VolumeBlur(gpui::FocusHandle),
    VolumeReturned(gpui::FocusHandle),
    VolumeCancelled(Instant),
    Volume,
    Seed,
    CrossedSliders(Instant),
    Seek,
    DefaultStep,
    ResetStep,
    SelectStep(usize),
    HoldOption,
    HoldDisabled,
    HoldEnabled,
    HoldRate(usize),
    Audio(Duration),
    AudioStatus,
    Overlay,
    Input(u32),
    Blue,
    PlayFocus,
    Resumed,
    Boosting(Instant, gpui::Keystroke),
    Restoring,
    Cancel,
    Dismiss,
    Reopen,
    Ended,
    ReplayButton,
    Replaying,
    Lost { at: Duration, row: usize },
    Recovered(Duration),
    ReleaseFailed,
    Restarted,
}

struct Probe {
    root: Entity<Desktop>,
    stage: Stage,
    file: PathBuf,
    _deadline: gpui::Task<()>,
    tick: usize,
    sample: Option<mpsc::Receiver<Result<macos_sample::Colors>>>,
    input: Option<mpsc::Receiver<Result<()>>>,
    old_cancel: Option<macos_probe::Button>,
}

// Keep the simulated resource alive until the native accessibility tree
// has presented the two-second warning. AppKit and GPUI paint independently.
fn close_with_delay(view: &mut Desktop, window: &mut Window, cx: &mut Context<Desktop>) {
    let slow = simulate("release");
    let earlier = view.retiring.take();
    let executor = cx.background_executor().clone();
    let deadline = Instant::now() + Duration::from_secs(6);
    let delay = executor.timer(Duration::from_millis(if slow { 2000 } else { 325 }));
    view.retiring = Some(
        cx.spawn_in(window, async move |root, cx| {
            if let Some(task) = earlier {
                task.await?;
            }
            delay.await;
            if slow {
                loop {
                    let status = root.update_in(cx, |view, window, _| {
                        if view.player.phase() != Phase::Closed || view.video.has_frame() {
                            return Ok(false);
                        }
                        macos_probe::named(
                            window,
                            "media-status",
                            "AXGroup",
                            Some("正在等待媒体资源释放，完成后将自动关闭"),
                        )
                    });
                    match status {
                        Ok(Ok(true)) => {
                            println!("iris-probe: AX release pending");
                            break;
                        }
                        Ok(Ok(false)) if Instant::now() < deadline => {
                            executor.timer(Duration::from_millis(32)).await;
                        }
                        failure => {
                            let reason = match failure {
                                Ok(Err(message)) => message,
                                Err(_) => "window disappeared before release",
                                _ => "missing slow shutdown status",
                            };
                            eprintln!("iris-probe failed: {reason}");
                            return Err(iris_media::Error::Worker);
                        }
                    }
                }
            }
            println!("iris-probe: delayed release");
            Ok(())
        })
        .shared(),
    );
    view.request_close(window, cx);
}

impl Probe {
    fn schedule(mut self, window: &mut Window) {
        window.on_next_frame(move |window, cx| match self.advance(window, cx) {
            Ok(false) => self.schedule(window),
            Ok(true) => self
                .root
                .update(cx, |view, cx| close_with_delay(view, window, cx)),
            Err(error) => {
                eprintln!("iris-probe failed: {error}");
                self.root
                    .update(cx, |view, cx| view.request_close(window, cx));
            }
        });
    }

    fn color(&mut self, window: &Window) -> Result<Option<macos_sample::Colors>> {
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

    fn reopen(&mut self, window: &mut Window, cx: &mut App) -> Result<()> {
        self.root.update(cx, |view, cx| {
            view.accept_inputs(
                iris_app::LocalBatch::route([iris_app::LocalInput::File(self.file.clone())]),
                window,
                cx,
            )
        });
        let next = self.root.read(cx);
        if next.player.phase() != Phase::Opening || next.video.has_frame() {
            return Err("new load retained a stale frame");
        }
        self.stage = Stage::Restarted;
        Ok(())
    }

    fn advance(&mut self, window: &mut Window, cx: &mut App) -> Result<bool> {
        let view = self.root.read(cx);
        let phase = view.player.phase();
        if view.command_failed {
            return Err("a playback command was not accepted");
        }
        let state = view.player.state();
        self.tick += 1;
        if self.tick == 1 || self.tick.is_multiple_of(120) {
            println!(
                "iris-probe: tick {} {phase:?} {} {} visible={} active={} ax={} speed={} volume={}",
                self.tick,
                state.position.as_millis(),
                view.video.has_frame(),
                window.is_visible(),
                window.is_window_active(),
                window.is_a11y_active(),
                state.speed_percent,
                state.volume
            );
        }
        if phase == Phase::Failed
            && !matches!(self.stage, Stage::Lost { .. } | Stage::ReleaseFailed)
        {
            return Err("media load failed");
        }
        match self.stage {
            Stage::Red
                if phase == Phase::Playing
                    && view.video.has_frame()
                    && state.position >= Duration::from_millis(100) =>
            {
                if let Some([[r, g, b], top, bottom]) = self.color(window)? {
                    if r < 175 || g > 80 || b > 80 {
                        return Err("expected red in composited window");
                    }
                    println!("iris-probe: red {r} {g} {b}");
                    orientation(top, bottom);
                    record_output(view);
                    self.stage = Stage::NativeButton;
                }
            }
            Stage::NativeButton => {
                if macos_probe::inspect(window, "transport", None)? {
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
            Stage::Paused(position, at)
                if at.elapsed() >= Duration::from_millis(250) && window.is_window_active() =>
            {
                if phase != Phase::Paused
                    || state.position.abs_diff(position) > Duration::from_millis(100)
                    || view.toggles != 1
                {
                    return Err("pause moved or was invoked twice");
                }
                println!("iris-probe: paused once");
                press_slider(window, cx, false)?;
                release_over_volume(window, cx)?;
                self.stage = Stage::VolumeDrag;
            }
            Stage::VolumeDrag if (72..=78).contains(&state.volume) => {
                let other = view.toggle_focus.clone();
                press_slider(window, cx, false)?;
                let pressed = window.focused(cx).ok_or("volume slider has no focus")?;
                window.focus(&other, cx);
                self.stage = Stage::VolumeBlur(pressed);
            }
            Stage::VolumeBlur(ref pressed)
                if (15..=21).contains(&state.volume) && view.toggle_focus.is_focused(window) =>
            {
                window.focus(pressed, cx);
                self.stage = Stage::VolumeReturned(pressed.clone());
            }
            Stage::VolumeReturned(ref pressed) if pressed.is_focused(window) => {
                release_over_volume(window, cx)?;
                self.stage = Stage::VolumeCancelled(Instant::now());
            }
            Stage::VolumeCancelled(start) if start.elapsed() >= Duration::from_millis(200) => {
                if !(15..=21).contains(&state.volume) {
                    return Err("a cancelled volume drag resumed after focus returned");
                }
                if !macos_input::slider(window, "volume", "音量", Slider::Set(37.))? {
                    return Err("native volume slider unavailable");
                }
                self.stage = Stage::Volume;
            }
            Stage::Volume if state.volume == 37 => {
                // The initial pause can land at the test target. Start from a
                // distinct known position so a no-op cannot satisfy the probe.
                if !macos_input::slider(window, "position", "播放进度", Slider::Set(3.))? {
                    return Err("native position slider unavailable");
                }
                self.stage = Stage::Seed;
            }
            Stage::Seed
                if phase == Phase::Paused
                    && state.position.abs_diff(Duration::from_secs(3))
                        <= Duration::from_millis(45) =>
            {
                if !read_slider(window, "volume", "音量", 37., 100.)?
                    || !read_slider(
                        window,
                        "position",
                        "播放进度",
                        state.position.as_secs_f64(),
                        10.,
                    )?
                {
                    window.refresh();
                    return Ok(false);
                }
                println!("iris-probe: AX volume 37");
                press_slider(window, cx, true)?;
                release_over_volume(window, cx)?;
                self.stage = Stage::CrossedSliders(Instant::now());
            }
            Stage::CrossedSliders(start) if start.elapsed() >= Duration::from_millis(200) => {
                if state.volume != 37
                    || phase != Phase::Paused
                    || state.position.abs_diff(Duration::from_secs(3)) > Duration::from_millis(45)
                {
                    return Err(
                        "timeline drag changed another control or committed outside the slider",
                    );
                }
                println!("iris-probe: slider drag isolated");
                if !macos_input::slider(window, "position", "播放进度", Slider::Set(1.5))? {
                    return Err("native position slider unavailable");
                }
                self.stage = Stage::Seek;
            }
            Stage::Seek
                if state.position.abs_diff(Duration::from_millis(1500))
                    <= Duration::from_millis(45)
                    && phase == Phase::Paused =>
            {
                if !read_slider(
                    window,
                    "position",
                    "播放进度",
                    state.position.as_secs_f64(),
                    10.,
                )? {
                    window.refresh();
                    return Ok(false);
                }
                println!("iris-probe: AX position 3 to 1.5");
                if !state.audio.is_some_and(|a| a.ordinal == 1 && a.count == 2)
                    || state.speed_percent != 100
                {
                    return Err("missing default track or incorrect initial speed");
                }
                send_key("]", window, cx)?;
                send_key("]", window, cx)?;
                self.stage = Stage::DefaultStep;
            }
            Stage::DefaultStep if state.speed_percent == 120 => {
                send_key("backspace", window, cx)?;
                self.stage = Stage::ResetStep;
            }
            Stage::ResetStep if state.speed_percent == 100 => {
                println!("iris-probe: default speed 120 reset 100");
                if !macos_probe::press(window, "speed-options")? {
                    return Err("speed options missing");
                }
                self.stage = Stage::SelectStep(0);
            }
            Stage::SelectStep(index) => {
                let steps = [
                    "倍速步长，0.10×",
                    "倍速步长，0.25×",
                    "倍速步长，0.01×",
                    "倍速步长，0.05×",
                    "倍速步长，0.10×",
                ];
                if !macos_probe::button_updated(window, "speed-step", steps[index])? {
                    window.refresh();
                    return Ok(false);
                }
                if index + 1 == steps.len() {
                    self.stage = Stage::HoldOption;
                    window.refresh();
                } else if macos_probe::press(window, "speed-step")? {
                    self.stage = Stage::SelectStep(index + 1);
                } else {
                    return Err("cannot change speed step");
                }
            }
            Stage::HoldOption
                if macos_probe::inspect(window, "speed-hold-right", Some("长按 → 加速，开"))? =>
            {
                if !macos_probe::inspect(window, "speed-rate", Some("临时倍速，2×"))?
                    || !macos_probe::press(window, "speed-hold-right")?
                {
                    return Err("cannot verify and disable default hold-right");
                }
                self.stage = Stage::HoldDisabled;
            }
            Stage::HoldDisabled
                if macos_probe::button_updated(window, "speed-hold-right", "长按 → 加速，关")? =>
            {
                if !macos_probe::press(window, "speed-hold-right")? {
                    return Err("cannot enable hold-right");
                }
                self.stage = Stage::HoldEnabled;
            }
            Stage::HoldEnabled
                if macos_probe::button_updated(window, "speed-hold-right", "长按 → 加速，开")? =>
            {
                self.stage = Stage::HoldRate(0);
            }
            Stage::HoldRate(index) => {
                let rates = ["临时倍速，2×", "临时倍速，2.5×", "临时倍速，3×"];
                if !macos_probe::button_updated(window, "speed-rate", rates[index])? {
                    window.refresh();
                    return Ok(false);
                }
                if index + 1 < rates.len() {
                    if !macos_probe::press(window, "speed-rate")? {
                        return Err("cannot change hold speed");
                    }
                    self.stage = Stage::HoldRate(index + 1);
                    return Ok(false);
                }
                send_key("escape", window, cx)?;
                let start = state.position;
                send_key("a", window, cx)?;
                for key in ["]", "]", "down", "up", "right"] {
                    send_key(key, window, cx)?;
                }
                self.stage = Stage::Audio(start);
            }
            Stage::Audio(start)
                if state.speed_percent == 120
                    && state.volume == 37
                    && state.audio.is_some_and(|a| a.ordinal == 2 && a.count == 2)
                    && state.position.abs_diff(start + Duration::from_secs(5))
                        <= Duration::from_millis(90) =>
            {
                if phase != Phase::Paused || view.toggles != 1 {
                    return Err("switching audio changed the play state");
                }
                window.refresh();
                self.stage = Stage::AudioStatus;
            }
            Stage::AudioStatus => {
                if !macos_probe::named(window, "audio-track", "AXGroup", Some("音轨 2/2"))?
                    || !macos_probe::named(
                        window,
                        "playback-rate",
                        "AXGroup",
                        Some("播放速度 1.20×"),
                    )?
                {
                    return Err("missing native transport status");
                }
                if !read_slider(window, "volume", "音量", 37., 100.)? {
                    return Err("native volume missing");
                }
                println!("iris-probe: audio 2/2 speed 120 volume 37 seek +5");
                let focus = view.toggle_focus.clone();
                window.focus(&focus, cx);
                window.resize(size(px(720.), px(480.)));
                send_key("cmd-g", window, cx)?;
                self.stage = Stage::Overlay;
            }
            Stage::Overlay if (px(715.)..=px(725.)).contains(&window.bounds().size.width) => {
                if !macos_probe::input(window)? {
                    window.refresh();
                    return Ok(false);
                }
                if let Some([[r, g, b], ..]) = self.color(window)? {
                    if r > 100 || g > 100 || b > 100 || r.max(g).max(b) < 8 {
                        return Ok(false);
                    }
                    if macos_probe::inspect(window, "transport", None)?
                        || macos_probe::named(window, "volume", "AXSlider", Some("音量"))?
                    {
                        return Err("background controls still exposed behind the jump dialog");
                    }
                    self.old_cancel = macos_probe::button(window, "jump-cancel")?;
                    println!("iris-probe: AX modal");
                    println!("iris-probe: overlay {r} {g} {b}");
                    self.stage = Stage::Input(0);
                }
            }
            Stage::Input(version) => {
                if let Some(rx) = &self.input {
                    match rx.try_recv() {
                        Ok(Ok(())) => {
                            self.input = None;
                            self.stage = Stage::Input(version + 1);
                        }
                        Ok(Err(error)) => return Err(error),
                        Err(mpsc::TryRecvError::Disconnected) => {
                            return Err("native input interrupted");
                        }
                        Err(mpsc::TryRecvError::Empty) => {}
                    }
                    return Ok(false);
                }
                let focus = view
                    .probe_draft(cx, version)
                    .ok_or("unexpected input draft")?;
                if !focus.is_focused(window) || phase != Phase::Paused || view.toggles != 1 {
                    return Err("input focus or playback changed");
                }
                if version == 0
                    && !view
                        .active_input(cx)
                        .is_some_and(|field| field.caret_queried)
                {
                    return Err("no time field caret query before native composition");
                }
                if version > 0
                    && !macos_input::text_is(window, if version == 3 { "00:06" } else { "时间" })?
                {
                    window.refresh();
                    return Ok(false);
                }
                let step = match version {
                    0 => macos_input::Step::Mark,
                    1 => macos_input::Step::Commit,
                    2 => macos_input::Step::Replace,
                    _ => {
                        println!("iris-probe: native composition committed and AX text verified");
                        send_key("enter", window, cx)?;
                        self.stage = Stage::Blue;
                        return Ok(false);
                    }
                };
                let root = self.root.clone();
                let target = focus.clone();
                self.input = Some(macos_input::run(window, cx, &focus, step, move |cx| {
                    root.read(cx).probe_draft(cx, version).as_ref() == Some(&target)
                }));
            }
            Stage::Blue
                if phase == Phase::Paused
                    && state.position.abs_diff(Duration::from_secs(6))
                        < Duration::from_millis(90)
                    && window.bounds().size.width <= px(725.) =>
            {
                if let Some([[r, g, b], top, bottom]) = self.color(window)? {
                    if b < 175 || r > 80 || g > 80 {
                        // The playback clock can acknowledge the seek before the new
                        // frame reaches the compositor. Poll the actual window again.
                        return Ok(false);
                    }
                    if !view.toggle_focus.is_focused(window) || macos_probe::input(window)? {
                        return Err("dialog focus or native node leaked after submission");
                    }
                    println!("iris-probe: blue {r} {g} {b}");
                    orientation(top, bottom);
                    let focus = self.root.read(cx).focus.clone();
                    window.focus(&focus, cx);
                    send_key("backspace", window, cx)?;
                    send_key("tab", window, cx)?;
                    self.stage = Stage::PlayFocus;
                }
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
                if state.speed_percent != 100
                    || !state.audio.is_some_and(|a| a.ordinal == 2 && a.count == 2)
                {
                    return Err("speed reset or selected track did not persist");
                }
                println!("iris-probe: speed reset");
                println!("iris-probe: keyboard resumed once");
                self.stage =
                    Stage::Boosting(Instant::now(), macos_probe::key_down("right", window, cx)?);
            }
            Stage::Boosting(start, ref key) if state.speed_percent == 300 => {
                if phase != Phase::Playing || start.elapsed() < Duration::from_millis(300) {
                    return Err("hold-right boosted too early or changed playback");
                }
                macos_probe::key_up(key.clone(), window, cx);
                self.stage = Stage::Restoring;
            }
            Stage::Restoring if state.speed_percent == 100 => {
                if phase != Phase::Playing || state.position >= Duration::from_secs(10) {
                    return Err("hold-right release also sought forward");
                }
                println!("iris-probe: hold right 300 restored 100");
                send_key("cmd-g", window, cx)?;
                self.stage = Stage::Cancel;
            }
            Stage::Cancel if macos_probe::input(window)? => {
                if !macos_probe::inspect(window, "jump-cancel", Some("取消"))? {
                    return Err("cancel button missing");
                }
                if self
                    .old_cancel
                    .take()
                    .ok_or("missing old cancel button")?
                    .perform_press()
                {
                    return Err("retired AX button targets the new dialog");
                }
                self.stage = Stage::Dismiss;
                window.refresh();
            }
            Stage::Dismiss => {
                if !macos_probe::input(window)?
                    || view
                        .probe_draft(cx, 0)
                        .is_none_or(|focus| !focus.is_focused(window))
                {
                    return Err("new dialog lost its draft or focus");
                }
                println!("iris-probe: retired AX cancel rejected");
                send_key("escape", window, cx)?;
                self.stage = Stage::Reopen;
            }
            Stage::Reopen if !macos_probe::input(window)? => {
                if !view.toggle_focus.is_focused(window)
                    || phase != Phase::Playing
                    || state.position < Duration::from_secs(6)
                    || view.toggles != 2
                {
                    return Err("cancel moved playback or lost focus");
                }
                println!("iris-probe: cancel restored focus");
                self.root.update(cx, |view, cx| {
                    view.perform(Action::Seek(Duration::from_millis(9730)), cx)
                });
                self.stage = Stage::Ended;
            }
            Stage::Ended if phase == Phase::Ended => {
                if state
                    .duration
                    .is_none_or(|v| v.is_zero() || v != state.timeline_position())
                {
                    return Err("progress is incomplete at EOF");
                }
                self.stage = Stage::ReplayButton;
                window.refresh();
            }
            Stage::ReplayButton if macos_probe::inspect(window, "transport", Some("重新播放"))? =>
            {
                if !read_slider(window, "position", "播放进度", 10., 10.)? {
                    return Err("native position missing");
                }
                println!("iris-probe: ended progress 100");
                if !macos_probe::press(window, "transport")? {
                    return Err("replay action not delivered");
                }
                self.stage = Stage::Replaying;
            }
            Stage::Replaying
                if phase == Phase::Playing
                    && (if simulate("loss") {
                        Duration::from_millis(500)
                    } else {
                        Duration::from_millis(100)
                    }..Duration::from_secs(3))
                        .contains(&state.position) =>
            {
                if view.toggles != 3 {
                    return Err("replay was not invoked once");
                }
                println!("iris-probe: AX replayed once");
                if simulate("loss") {
                    let at = state.position;
                    let row = view
                        .player
                        .queue_row()
                        .ok_or("missing queue row before surface loss")?;
                    // Actually detach the endpoint. The next media delivery
                    // must fail in the same present path as a lost view and
                    // trigger the real SoftwareProbe -> recover_video path.
                    self.root
                        .update(cx, |view, _| view.video.disable_surface(window));
                    self.stage = Stage::Lost { at, row };
                } else if simulate("release") {
                    // Also join the real player. The injected prior task only
                    // changes the completed result, never the cleanup itself.
                    self.root.update(cx, |view, cx| {
                        view.retiring = Some(
                            cx.background_executor()
                                .spawn(async { Err(iris_media::Error::Worker) })
                                .shared(),
                        );
                    });
                    self.reopen(window, cx)?;
                    self.stage = Stage::ReleaseFailed;
                } else {
                    self.reopen(window, cx)?;
                }
            }
            Stage::Lost { at, row } if phase == Phase::Failed => {
                if view.video.has_frame() {
                    return Err("failed playback retained a stale frame");
                }
                if !view.settings_focus.is_focused(window) {
                    return Err("failed playback did not return focus to settings");
                }
                if !macos_probe::inspect(window, "settings", Some("设置"))? {
                    return Ok(false);
                }
                let Some((load, _, _)) = view.software_offer(row) else {
                    return Ok(false);
                };
                println!("iris-probe: injected surface loss");
                println!("iris-probe: software offer ready");
                self.root
                    .update(cx, |view, cx| view.recover_video(load, row, window, cx));
                self.stage = Stage::Recovered(at);
            }
            Stage::Recovered(at) if phase == Phase::Paused && view.video.has_frame() => {
                if view.video.image().is_none() {
                    return Err("in-place recovery did not present a software frame");
                }
                if state.position.abs_diff(at) > Duration::from_millis(350) {
                    return Err("in-place software recovery lost the interrupted position");
                }
                if let Some([[r, g, b], top, bottom]) = self.color(window)? {
                    if r < 175 || g > 80 || b > 80 {
                        return Err("in-place software recovery did not render red frame");
                    }
                    orientation(top, bottom);
                    println!("iris-probe: recovered in place");
                    self.reopen(window, cx)?;
                }
            }
            Stage::ReleaseFailed if phase == Phase::Failed => {
                if view.video.has_frame() {
                    return Err("failed playback retained a stale frame");
                }
                if !view.settings_focus.is_focused(window) {
                    return Err("failed playback did not return focus to settings");
                }
                if !macos_probe::inspect(window, "settings", Some("设置"))? {
                    return Ok(false);
                }
                println!("iris-probe: injected release failure");
                self.reopen(window, cx)?;
            }
            Stage::Restarted
                if phase == Phase::Playing
                    && view.video.has_frame()
                    && state.position > Duration::from_millis(120) =>
            {
                if state.volume != 37
                    || state.position >= Duration::from_secs(5)
                    || !state.audio.is_some_and(|a| a.ordinal == 1 && a.count == 2)
                    || state.speed_percent != 100
                {
                    return Err("reopened file lost volume or carried over transport state");
                }
                if let Some([[r, g, b], top, bottom]) = self.color(window)? {
                    if r < 175 || g > 80 || b > 80 {
                        return Err("reopened window did not return to red");
                    }
                    println!("iris-probe: reopened {r} {g} {b}");
                    orientation(top, bottom);
                    record_output(view);
                    return Ok(true);
                }
            }
            _ => {}
        }
        Ok(false)
    }
}

impl Desktop {
    pub(crate) fn probe_draft(&self, cx: &gpui::App, expected: u32) -> Option<gpui::FocusHandle> {
        let field = self.active_input(cx)?;
        let draft = &field.draft;
        let text = match expected {
            0 => "",
            1 | 2 => "时间",
            3 => "00:06",
            _ => return None,
        };
        (draft.revision == expected
            && draft.text == text
            && draft.mark.is_some() == (expected == 1)
            && draft.error.is_none()
            && draft.caret == text.len()
            && draft.anchor == draft.caret)
            .then(|| field.focus.clone())
    }
}
