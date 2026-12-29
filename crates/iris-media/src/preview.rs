//! An optional, single-frame decoder with its own clock, renderer and events.
//! It receives a revision of the selected input, never the playback client.
use super::{Error, Frame, Playback, Shared, VideoOutput, renderer::Renderer};
use iris_base::{
    fs_util::FileStamp,
    rt::{CancelToken, ThreadRole, spawn_thread},
};
use iris_core::LoadId;
use iris_mpv::{Event, Mpv, RenderHandle};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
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
struct Slot;

impl Slot {
    fn acquire() -> Result<Self, Error> {
        BUSY.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .map(|_| Self)
            .map_err(|_| Error::Busy)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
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
        let slot = Slot::acquire()?;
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

fn open(at: Duration) -> iris_mpv::Result<Arc<Mpv>> {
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
        ("hr-seek", "yes"),
    ] {
        client.set_option(name, value)?;
    }
    client.set_option("start", &format!("{:.6}", at.as_secs_f64()))?;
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
    let until = Instant::now() + LIMIT;
    let ready = || live() && Instant::now() < until;
    if !ready() || !source.valid() {
        return None;
    }
    let client = open(target).ok()?;
    let mut renderer =
        Renderer::new(RenderHandle::new(client.clone()), VideoOutput::Software).ok()?;
    if !ready() || !source.valid() {
        return None;
    }
    renderer.load(&client, source.path.to_str()?).ok()?;
    let mut loaded = false;
    let mut restarted = false;
    let mut picture = None;
    while ready() {
        while let Some(event) = client.wait_event(0.) {
            if !ready() {
                return None;
            }
            match event {
                Event::FileLoaded => loaded = true,
                Event::PlaybackRestart if loaded => restarted = true,
                Event::Seek => {
                    picture = None;
                    restarted = false;
                }
                Event::CommandReply { error, .. } if error < 0 => return None,
                Event::EndFile { .. } | Event::Shutdown | Event::QueueOverflow => return None,
                _ => {}
            }
        }
        if let Some(frame) = renderer.present(Some(SIZE), false, Instant::now()).ok()? {
            picture = Some(frame);
        }
        if restarted
            && let Some(Frame::Bgra {
                width,
                height,
                bgra,
            }) = picture.take()
        {
            // The independent client has no audio and remains paused, so its
            // clock describes this frame even when video-pts is unavailable.
            let seconds = client
                .get_property_f64("video-pts")
                .or_else(|_| client.get_property_f64("time-pos"))
                .ok()?;
            let at = Duration::try_from_secs_f64(seconds).ok()?;
            return (ready() && source.valid()).then_some(Thumbnail {
                load,
                at,
                width,
                height,
                bgra,
            });
        }
        thread::park_timeout(Duration::from_millis(12));
    }
    None
}

#[cfg(test)]
mod tests;
