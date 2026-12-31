//! Exercise the ordinary viewer with the synthetic H.264 window fixture.
//! Drive the media and details controls, then export their painted snapshot
//! into an isolated directory without opening a picker or using a clipboard.
use super::{
    Action, CancelToken, Content, Desktop, ENCODE, Fonts, Format, Mode, capture, destination,
};
use crate::platform;
use gpui::{App, AsyncApp, Context, Entity, Window, WindowHandle};
use iris_app::{Action as Playback, LoadId, Phase, SubtitleSlot, VideoAction, shortcuts::Command};
use iris_media::{SubtitleTrack, VideoAspect};
use std::{
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

type Handle = WindowHandle<Desktop>;
type Result<T> = std::result::Result<T, &'static str>;
const CLOSED: &str = "capture window closed";
const PRIMARY: &str = "HHH 主 Iris";
const SECONDARY: &str = "副 MMM";

fn fixture(root: &Path, cwd: &Path, clip: &Path) -> bool {
    root.is_absolute()
        && root == cwd
        && root
            .file_name()
            .is_some_and(|name| name.as_encoded_bytes().starts_with(b"iris-capture-"))
        && clip == root.join("capture.mp4")
}

impl Desktop {
    pub(in crate::ui) fn probe_capture(root: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let software = platform::simulate("capture-software");
        if !(software || platform::simulate("capture")) || root.read(cx).mode != Mode::Normal {
            return;
        }
        let dir = env::temp_dir();
        let mut args = env::args_os().skip(1);
        let (Some(marker), Some(clip), None, Ok(cwd)) =
            (args.next(), args.next(), args.next(), env::current_dir())
        else {
            return;
        };
        if marker != "--" || !fixture(&dir, &cwd, Path::new(&clip)) {
            return;
        }
        let Some(dir) = crate::startup::resolve_local(&dir) else {
            return;
        };
        let Some(handle) = window.window_handle().downcast::<Desktop>() else {
            return;
        };
        if software {
            root.update(cx, |view, _| view.video.disable_surface(window));
        }
        cx.spawn(async move |cx| {
            if let Err(message) = run(handle, dir, cx).await {
                eprintln!("iris-probe failed: {message}");
            }
            let _ = cx.update(|cx| handle.update(cx, Desktop::request_close));
        })
        .detach();
    }
}

fn update<T>(
    handle: Handle,
    cx: &AsyncApp,
    work: impl FnOnce(&mut Desktop, &mut Window, &mut Context<Desktop>) -> Result<T>,
) -> Result<T> {
    cx.update(|cx| handle.update(cx, work))
        .map_err(|_| CLOSED)?
}

async fn wait<T>(
    handle: Handle,
    cx: &AsyncApp,
    mut step: impl FnMut(&mut Desktop, &mut Window, &mut Context<Desktop>) -> Result<Option<T>>,
) -> Result<T> {
    let until = Instant::now() + Duration::from_secs(7);
    while Instant::now() < until {
        let value = update(handle, cx, |view, window, cx| {
            if view.command_failed || view.player.phase() == Phase::Failed {
                return Err("capture playback or command failed");
            }
            if !window.is_visible() || !window.is_window_active() {
                return Ok(None);
            }
            step(view, window, cx)
        })?;
        if let Some(value) = value {
            return Ok(value);
        }
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
    Err("no matching painted capture before deadline")
}

async fn paused_pair(handle: Handle, clip: &Path, cx: &AsyncApp) -> Result<LoadId> {
    let owner = wait(handle, cx, |view, window, cx| {
        if view.player.phase() != Phase::Playing
            || view.player.state().position < Duration::from_millis(200)
            || !view.screenshot_available()
            || !platform::probe_display(window, cx)?
        {
            return Ok(None);
        }
        let batch = view.inputs.gallery_batch();
        if batch.items().len() != 1 || batch.playback() != Some(clip) {
            return Err("capture source changed");
        }
        let owner = view.command_owner().ok_or("missing playback owner")?;
        view.perform(Playback::Toggle, cx);
        Ok(Some(owner))
    })
    .await?;
    for (slot, text) in [
        (SubtitleSlot::Primary, PRIMARY),
        (SubtitleSlot::Secondary, SECONDARY),
    ] {
        wait(handle, cx, |view, _, cx| {
            if view.command_owner() != Some(owner) {
                return Err("capture load changed");
            }
            if view.player.phase() != Phase::Paused
                || (slot == SubtitleSlot::Secondary
                    && view.subtitles.snapshot.primary.as_deref() != Some(PRIMARY))
            {
                return Ok(None);
            }
            let source = format!("1\n00:00:00,000 --> 00:00:10,000\n{text}\n");
            let track = SubtitleTrack::parse("srt", &source).ok_or("invalid probe caption")?;
            view.attach_subtitle(owner, slot, track, cx);
            Ok(Some(()))
        })
        .await?;
    }
    Ok(owner)
}

#[derive(Clone, Copy, PartialEq)]
enum Case {
    Plain,
    Both,
    Jpeg,
    Crop,
    Turned,
}

impl Case {
    fn group(self) -> &'static str {
        match self {
            Self::Plain | Self::Jpeg => "bare",
            Self::Both => "both",
            Self::Crop => "crop",
            Self::Turned => "turned",
        }
    }

    fn controls(
        self,
        view: &mut Desktop,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> Result<CancelToken> {
        view.begin_details(window, cx);
        let dialog = view.details.dialog.as_ref().ok_or("no capture dialog")?;
        if !dialog.body.contains("类型\t视频\n")
            || !dialog.body.contains("主字幕\t第 1 轨\n副字幕\t第 2 轨\n")
            || ![
                Action::CaptureCaptions,
                Action::CaptureFormat,
                Action::SaveFrame,
                Action::CopyFrame,
            ]
            .iter()
            .all(|a| dialog.buttons.iter().any(|(mounted, _)| mounted == a))
        {
            return Err("incorrect capture details or commands");
        }
        let grant = dialog.access.token.clone();
        let captions = self == Self::Both;
        let format = if self == Self::Jpeg {
            Format::Jpeg
        } else {
            Format::Png
        };
        let options = &view.details.capture;
        if self == Self::Plain && (!options.captions || options.format != Format::Png) {
            return Err("unexpected capture defaults");
        }
        if options.captions != captions {
            view.detail_action(Action::CaptureCaptions, &grant, window, cx);
        }
        if view.details.capture.format != format {
            view.detail_action(Action::CaptureFormat, &grant, window, cx);
        }
        let actual = &view.details.capture;
        if actual.captions != captions
            || actual.format != format
            || view.share_details(&grant).is_none()
        {
            return Err("capture options were not applied");
        }
        Ok(grant)
    }
}

async fn run(handle: Handle, dir: PathBuf, cx: &AsyncApp) -> Result<()> {
    let owner = paused_pair(handle, &dir.join("capture.mp4"), cx).await?;
    let dir = dir.join("frames");
    fs::create_dir(&dir).map_err(|_| "unavailable capture directory")?;
    for name in ["bare", "both", "crop", "turned", "cancelled"] {
        fs::create_dir(dir.join(name)).map_err(|_| "could not reserve capture case")?;
    }
    let mut first_scene = None;
    for case in [
        Case::Plain,
        Case::Both,
        Case::Jpeg,
        Case::Crop,
        Case::Turned,
    ] {
        let (shot, token, include, format, fonts) = wait(handle, cx, |view, window, cx| {
            if view.command_owner() != Some(owner) || view.player.phase() != Phase::Paused {
                return Err("screenshot no longer authorized");
            }
            let Some(shot) = view.video.screenshot(owner) else {
                return Ok(None);
            };
            let (layout, cues, viewport, output) = shot.probe_scene();
            let cropped = matches!(case, Case::Crop | Case::Turned);
            let aspect = if cropped {
                VideoAspect::FillCrop
            } else {
                VideoAspect::Original
            };
            if cues.primary.as_deref() != Some(PRIMARY)
                || cues.secondary.as_deref() != Some(SECONDARY)
                || layout.aspect() != aspect
                || layout.rotation() != if case == Case::Turned { 90 } else { 0 }
                || view.video.layout() != Some(layout)
            {
                return Ok(None);
            }
            if !view.command_available(Command::TakeScreenshot, Some(owner)) {
                return Err("screenshot command missing");
            }
            if case == Case::Plain {
                let [w, h] = viewport;
                println!("iris-probe: capture {output} {w} {h}");
                first_scene = Some((viewport, output));
            } else if first_scene != Some((viewport, output)) {
                return Err("capture viewport or backend changed");
            }
            let token = case.controls(view, window, cx)?;
            let options = &view.details.capture;
            let fonts = if options.captions {
                Fonts::current(cx)
            } else {
                None
            };
            Ok(Some((shot, token, options.captions, options.format, fonts)))
        })
        .await?;

        let folder = dir.join(case.group());
        let cancelled = dir.join("cancelled");
        let grant = token.clone();
        let (resume, retired) = futures::channel::oneshot::channel();
        let (prepared, ready) = futures::channel::oneshot::channel();
        let work = cx.background_executor().spawn(async move {
            let frame = {
                let _one = ENCODE.try_lock().ok_or("unexpected competing export")?;
                shot.prepare(include, Some(format), fonts, &grant)
                    .map_err(|_| "capture encoding failed")?
            };
            if frame.captions != include || frame.width == 0 || frame.height == 0 {
                return Err("capture lost dimensions or captions");
            }
            let Content::File(bytes) = frame.content else {
                return Err("unexpected clipboard route");
            };
            let choose = |folder: &Path| {
                destination(folder, format.filename()).map_err(|_| "could not select file")
            };
            let pending = choose(&folder)?;
            let stale = choose(&folder)?;
            capture::save(pending, &bytes, &grant).map_err(|_| "capture save failed")?;
            let conflict = capture::save(stale, b"must not replace", &grant);
            if !matches!(conflict, Err(e) if e.kind() == ErrorKind::AlreadyExists) {
                return Err("concurrent destination was not protected");
            }
            let saved =
                fs::read(folder.join(format.filename())).map_err(|_| "missing saved file")?;
            if saved != bytes {
                return Err("conflict damaged the saved image");
            }
            // Hold the second selection across the real Close action. A fast
            // encoder cannot accidentally run ahead of cancellation.
            let denied = choose(&cancelled)?;
            prepared.send(()).map_err(|_| CLOSED)?;
            retired.await.map_err(|_| CLOSED)?;
            let late = capture::save(denied, &bytes, &grant);
            if !matches!(late, Err(e) if e.kind() == ErrorKind::Interrupted) {
                return Err("cancelled capture was not rejected");
            }
            Ok(())
        });
        if ready.await.is_err() {
            work.await?;
            return Err("capture did not reach publication");
        }
        update(handle, cx, |view, window, cx| {
            view.detail_action(Action::Close, &token, window, cx);
            if !token.is_cancelled()
                || view.share_details(&token).is_some()
                || view.command_owner() != Some(owner)
            {
                return Err("closing the dialog did not revoke its grant");
            }
            if case == Case::Jpeg {
                for _ in 0..4 {
                    view.perform(Playback::Video(VideoAction::CycleAspect), cx);
                }
            } else if case == Case::Crop {
                view.perform(Playback::Video(VideoAction::RotateClockwise), cx);
            }
            Ok(())
        })?;
        resume.send(()).map_err(|_| "capture task was lost")?;
        work.await?;
    }
    println!("iris-probe: capture cancelled and conflict refused");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restrict_driver_to_its_literal_temporary_input() {
        let root = env::temp_dir().join("iris-capture-example");
        let file = root.join("capture.mp4");
        assert!(fixture(&root, &root, &file));
        assert!(!fixture(&root, &env::temp_dir(), &file));
        assert!(!fixture(&root, &root, &root.join("other.mp4")));
        assert!(!fixture(&root, &root, &root.join("../capture.mp4")));
        assert!(!fixture(&env::temp_dir(), &env::temp_dir(), &file));
    }
}
