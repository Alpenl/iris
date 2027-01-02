//! An optional, single-frame decoder with its own clock, renderer and events.
//! It receives a revision of the selected input, never the playback client.
use super::{Error, Frame, Playback, Shared, VideoOutput, renderer::Renderer, thumbnail};
use iris_base::{
    fs_util::FileStamp,
    rt::{CancelToken, ThreadRole, spawn_thread},
};
use iris_core::LoadId;
use iris_mpv::{Event, Mpv, RenderHandle};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const SIZE: (u32, u32) = (192, 108);
const LIMIT: Duration = Duration::from_millis(1600);

#[derive(Debug)]
pub struct Thumbnail {
    pub load: LoadId,
    /// Position of the decoded picture, which can differ from the request.
    pub at: Duration,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

#[derive(Clone)]
pub(super) struct Grant {
    path: PathBuf,
    stamp: FileStamp,
}

impl Grant {
    pub(super) fn capture(path: &Path) -> Option<Self> {
        if !path.is_absolute() {
            return None;
        }
        Some(Self {
            path: path.to_owned(),
            stamp: FileStamp::read(path).ok()??,
        })
    }

    fn valid(&self) -> bool {
        FileStamp::read(&self.path).ok().flatten() == Some(self.stamp)
    }
}

// Even across many windows allow only one low-priority decoder. Busy callers
// retain the time label and can retry only if the latest pointer is still live.
static BUSY: AtomicBool = AtomicBool::new(false);
// A list full of videos must not take the slot from the hover preview.
static POSTER: AtomicBool = AtomicBool::new(false);

struct GateState {
    active: usize,
    shutting_down: bool,
}

/// Process-wide barrier for standalone `libmpv` preview/poster/probe decoders
/// so app exit never tears down C static state while a background capture is
/// still inside `Mpv` / `SoftwareRenderer` FFI.
struct PreviewGate {
    shutting_down: AtomicBool,
    state: Mutex<GateState>,
    drained: Condvar,
}

struct ActiveGuard<'a>(&'a PreviewGate);

impl PreviewGate {
    const fn new() -> Self {
        Self {
            shutting_down: AtomicBool::new(false),
            state: Mutex::new(GateState {
                active: 0,
                shutting_down: false,
            }),
            drained: Condvar::new(),
        }
    }

    fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::Acquire)
    }

    fn enter(&self) -> Option<ActiveGuard<'_>> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.shutting_down {
            return None;
        }
        state.active += 1;
        Some(ActiveGuard(self))
    }

    fn drain(&self) {
        self.shutting_down.store(true, Ordering::Release);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.shutting_down = true;
        while state.active > 0 {
            state = self.drained.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.active -= 1;
        if state.active == 0 {
            self.0.drained.notify_all();
        }
    }
}

static GATE: PreviewGate = PreviewGate::new();

/// Abort any in-flight standalone `libmpv` preview/poster/probe decoders and
/// block until every active instance has completed `mpv_terminate_destroy`.
pub fn drain_previews() {
    GATE.drain();
}

struct Slot(&'static AtomicBool);

impl Slot {
    fn acquire(flag: &'static AtomicBool) -> Result<Self, Error> {
        flag.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .map(|_| Self(flag))
            .map_err(|_| Error::Busy)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn active(shared: &Shared, cancel: &CancelToken) -> bool {
    !cancel.is_cancelled()
        && !shared.stop.is_cancelled()
        && shared.visible.load(Ordering::Acquire)
        && shared.timed_video.load(Ordering::Acquire)
}

impl Playback {
    /// Never starts work until the original video has supplied a timed frame.
    /// The callback executes on the preview worker. It may only post a result.
    pub fn preview(
        &mut self,
        at: Duration,
        cancel: CancelToken,
        complete: impl FnOnce(Option<Thumbnail>) + Send + 'static,
    ) -> Result<(), Error> {
        if !active(&self.shared, &cancel) {
            return Err(Error::Closed);
        }
        let source = self.shared.preview_source.get().ok_or(Error::Open)?.clone();
        if self
            .preview_worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
        {
            return Err(Error::Busy);
        }
        let slot = Slot::acquire(&BUSY)?;
        let id = self.id;
        let shared = Arc::clone(&self.shared);
        let worker = spawn_thread(ThreadRole::VideoPreviewWorker, move || {
            let _slot = slot;
            let live = || active(&shared, &cancel);
            let result = decode(&source, id, at, live);
            if live() {
                complete(result);
            }
        })
        .map_err(|_| Error::Worker)?;
        // A replaced handle is known to have exited. The last active worker
        // is always joined by Playback::shutdown off the UI thread.
        self.preview_worker = Some(worker);
        Ok(())
    }
}

/// A probe can outlive shutdown of the failed renderer, but never changes
/// the input or takes an audio device. Call check off the foreground thread.
pub struct SoftwareProbe {
    source: Grant,
    load: LoadId,
    position: Duration,
}

/// Produced only by a real, paused software decode at the selected position.
pub struct SoftwareResume(SoftwareProbe);

impl Playback {
    pub fn software_probe(&self, path: &Path, position: Duration) -> Option<SoftwareProbe> {
        let source = self.shared.preview_source.get()?;
        if source.path != path || position.is_zero() || self.shared.stop.is_cancelled() {
            return None;
        }
        Some(SoftwareProbe {
            source: source.clone(),
            load: self.id,
            position,
        })
    }
}

impl SoftwareProbe {
    pub fn check(self, cancel: &CancelToken) -> Option<SoftwareResume> {
        let _slot = Slot::acquire(&BUSY).ok()?;
        let frame = decode(&self.source, self.load, self.position, || {
            !cancel.is_cancelled()
        })?;
        // A decoder which silently starts at the beginning cannot promise
        // position recovery. Allow only a nearby video frame.
        (frame.at.abs_diff(self.position) <= Duration::from_millis(250) && !cancel.is_cancelled())
            .then_some(SoftwareResume(self))
    }
}

impl SoftwareResume {
    /// Reopen on a fresh media worker. File checks must run on the worker
    /// again, since the user may have left the offer on screen indefinitely.
    pub fn start(
        self,
        id: LoadId,
        path: PathBuf,
        levels: iris_core::AudioLevels,
        audio: crate::AudioRoute,
        notify: impl Fn() + Send + 'static,
    ) -> Result<Playback, Error> {
        if self.0.load == id || self.0.source.path != path {
            return Err(Error::Open);
        }
        Playback::start_inner::<false>(
            id,
            path,
            levels,
            crate::PlaybackOptions {
                video: VideoOutput::Software,
                audio,
                input: Default::default(),
            },
            Some(self),
            notify,
        )
    }

    pub(super) fn position(&self) -> Duration {
        self.0.position
    }

    pub(super) fn verify(&self) -> Result<(), Error> {
        self.0.source.valid().then_some(()).ok_or(Error::Open)
    }
}

/// One frame from early in a local video, for a list row. The arguments and
/// `Ok(None)` mean the same as in `thumbnail::load_indexed`.
pub fn poster(
    path: &Path,
    observed: Option<FileStamp>,
    previous: Option<FileStamp>,
    stop: &CancelToken,
) -> Result<Option<thumbnail::Thumbnail>, Error> {
    let source = Grant::capture(path).ok_or(Error::Open)?;
    if observed.is_some_and(|stamp| stamp != source.stamp) {
        return Err(Error::Open);
    }
    if previous == Some(source.stamp) {
        return Ok(None);
    }
    // Openings are often black.
    still(&source, "10%", SIZE, stop).map(Some)
}

/// A larger frame from where the user stopped watching a local video.
pub fn resume_frame(
    path: &Path,
    at: Duration,
    size: (u32, u32),
    stop: &CancelToken,
) -> Result<thumbnail::Thumbnail, Error> {
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    if !(1..=4096).contains(&size.0)
        || !(1..=4096).contains(&size.1)
        || u64::from(size.0) * u64::from(size.1) > 1920 * 1080
    {
        return Err(Error::ImageLimit);
    }
    let source = Grant::capture(path).ok_or(Error::Open)?;
    still(&source, &format!("{:.3}", at.as_secs_f64()), size, stop)
}

/// The nearest keyframe is good enough and does not decode up to an exact position.
fn still(
    source: &Grant,
    start: &str,
    size: (u32, u32),
    stop: &CancelToken,
) -> Result<thumbnail::Thumbnail, Error> {
    let _slot = loop {
        if stop.is_cancelled() || GATE.is_shutting_down() {
            return Err(Error::Closed);
        }
        match Slot::acquire(&POSTER) {
            Ok(slot) => break slot,
            Err(_) => thread::park_timeout(Duration::from_millis(16)),
        }
    };
    let (_, width, height, bgra) = capture(source, start, false, size, || !stop.is_cancelled())
        .ok_or_else(|| {
            if stop.is_cancelled() {
                Error::Closed
            } else {
                Error::Open
            }
        })?;
    Ok(thumbnail::Thumbnail {
        revision: source.stamp,
        width,
        height,
        bgra,
    })
}

fn open(start: &str, exact: bool) -> iris_mpv::Result<Arc<Mpv>> {
    let mut client = super::local::local_client()?;
    for (name, value) in [
        ("pause", "yes"),
        ("aid", "no"),
        ("sid", "no"),
        ("osd-level", "0"),
        ("cache", "no"),
        ("demuxer-readahead-secs", "0"),
        ("demuxer-max-bytes", "4MiB"),
        ("vd-lavc-threads", "1"),
        ("hr-seek", if exact { "yes" } else { "no" }),
    ] {
        client.set_option(name, value)?;
    }
    client.set_option("start", start)?;
    client.initialize()?;
    client.bind_event_thread()?;
    Ok(Arc::new(client))
}

fn decode(
    source: &Grant,
    load: LoadId,
    target: Duration,
    live: impl Fn() -> bool,
) -> Option<Thumbnail> {
    let (at, width, height, bgra) = capture(
        source,
        &format!("{:.6}", target.as_secs_f64()),
        true,
        SIZE,
        live,
    )?;
    Some(Thumbnail {
        load,
        at,
        width,
        height,
        bgra,
    })
}

fn capture(
    source: &Grant,
    start: &str,
    exact: bool,
    size: (u32, u32),
    live: impl Fn() -> bool,
) -> Option<(Duration, u32, u32, Vec<u8>)> {
    let until = Instant::now() + LIMIT;
    let ready = || !GATE.is_shutting_down() && live() && Instant::now() < until;
    if !ready() || !source.valid() {
        return None;
    }
    // Hold the gate guard outside `client` and `renderer` so their drops
    // complete libmpv teardown before `drain_previews()` can return.
    let _guard = GATE.enter()?;
    let client = open(start, exact).ok()?;
    let mut renderer =
        Renderer::new(RenderHandle::new(client.clone()), VideoOutput::Software).ok()?;
    if !ready() || !source.valid() {
        return None;
    }
    renderer.load(&client, source.path.to_str()?).ok()?;
    let (mut loaded, mut restarted, mut picture) = (false, false, None);
    while ready() {
        while let Some(event) = client.wait_event(0.) {
            if !ready() {
                return None;
            }
            match event {
                Event::FileLoaded => loaded = true,
                Event::PlaybackRestart if loaded => restarted = true,
                Event::Seek => (picture, restarted) = (None, false),
                Event::CommandReply { error, .. } if error < 0 => return None,
                Event::EndFile { .. } | Event::Shutdown | Event::QueueOverflow => return None,
                _ => {}
            }
        }
        if let Some(frame) = renderer.present(Some(size), false, Instant::now()).ok()? {
            picture = Some(frame);
        }
        if restarted
            && let Some(Frame::Bgra {
                width,
                height,
                bgra,
            }) = picture.take()
        {
            let seconds = client
                .get_property_f64("video-pts")
                .or_else(|_| client.get_property_f64("time-pos"))
                .ok()?;
            let at = Duration::try_from_secs_f64(seconds).ok()?;
            return (ready() && source.valid()).then_some((at, width, height, bgra));
        }
        thread::park_timeout(Duration::from_millis(12));
    }
    None
}

#[cfg(test)]
mod tests;
