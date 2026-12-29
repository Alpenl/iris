//! The worker owns the still decoder or libmpv renderer. The desktop exchanges
//! small commands and the latest image, never decoder handles or a frame queue.
#![forbid(unsafe_code)]

use iris_base::rt::{CancelToken, ThreadRole, spawn_thread};
use iris_core::{Action, Command, LoadId, State};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{SyncSender, TrySendError, sync_channel},
    },
    thread::JoinHandle,
};

mod renderer;
#[cfg(test)]
mod timeline;
mod worker;

#[cfg(target_os = "macos")]
pub use iris_mpv::render::SurfaceFrame;

#[derive(Debug, Clone, Copy)]
pub enum VideoOutput {
    Software,
    #[cfg(target_os = "macos")]
    PreferSurface,
}

#[derive(Debug)]
pub enum Frame {
    /// Packed BGRA for GPUI's single-frame image upload.
    Bgra {
        width: u32,
        height: u32,
        bgra: Vec<u8>,
    },
    #[cfg(target_os = "macos")]
    Surface(SurfaceFrame),
}

#[derive(Debug)]
pub struct Update {
    pub id: LoadId,
    pub state: State,
    pub frame: Option<Frame>,
    pub rejected: Option<Action>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Open,
    ImageLimit,
    Decoder,
    Audio,
    Render,
    Surface,
    Busy,
    Closed,
    Worker,
}

type Delivery = Result<Update, Error>;

struct Shared {
    output: VideoOutput,
    latest: Mutex<Option<Delivery>>,
    stop: CancelToken,
    visible: AtomicBool,
}

impl Shared {
    fn new(output: VideoOutput) -> Self {
        Self {
            output,
            latest: Mutex::new(None),
            stop: CancelToken::new(),
            visible: AtomicBool::new(true),
        }
    }

    fn publish(&self, mut delivery: Delivery) {
        let mut slot = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        // A clock tick may supersede state but must never erase an undrawn
        // image. Release the displaced buffer outside the critical section.
        if let (Ok(latest), Some(Ok(previous))) = (&mut delivery, slot.as_mut()) {
            if latest.frame.is_none() {
                latest.frame = previous.frame.take();
            }
            if latest.rejected.is_none() {
                latest.rejected = previous.rejected;
            }
        }
        let old = slot.replace(delivery);
        drop(slot);
        drop(old);
    }
}

pub struct Playback {
    id: LoadId,
    shared: Arc<Shared>,
    commands: SyncSender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl Playback {
    /// The notifier runs on the worker, outside all locks. It must only post
    /// a coalescible signal, and never block or call UI code.
    pub fn start(
        id: LoadId,
        path: PathBuf,
        volume: u8,
        notify: impl Fn() + Send + 'static,
    ) -> Result<Self, Error> {
        Self::start_with_output(id, path, volume, VideoOutput::Software, notify)
    }

    /// As with `start`, notifications may only post a wakeup. Native presentation
    /// is optional. A client selecting it must also accept software frames.
    pub fn start_with_output(
        id: LoadId,
        path: PathBuf,
        volume: u8,
        output: VideoOutput,
        notify: impl Fn() + Send + 'static,
    ) -> Result<Self, Error> {
        if !path.is_absolute() || path.to_str().is_none() {
            return Err(Error::Open);
        }
        let shared = Arc::new(Shared::new(output));
        let inner = Arc::clone(&shared);
        let (commands, incoming) = sync_channel(8);
        let thread = spawn_thread(ThreadRole::MpvEventPump, move || {
            let result = worker::run(id, &path, volume.min(100), &inner, incoming, &notify);
            if let Err(failure) = result
                && !inner.stop.is_cancelled()
            {
                inner.publish(Err(failure));
                notify();
            }
        })
        .map_err(|_| Error::Worker)?;
        Ok(Self {
            id,
            shared,
            commands,
            thread: Some(thread),
        })
    }

    pub fn id(&self) -> LoadId {
        self.id
    }

    pub fn take(&self) -> Option<Delivery> {
        self.shared
            .latest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    pub fn send(&self, command: Command) -> Result<(), Error> {
        if command.id() != self.id || self.shared.stop.is_cancelled() {
            return Err(Error::Closed);
        }
        self.commands
            .try_send(command)
            .map_err(|error| match error {
                TrySendError::Full(_) => Error::Busy,
                TrySendError::Disconnected(_) => Error::Closed,
            })?;
        self.wake();
        Ok(())
    }

    pub fn set_visible(&self, visible: bool) {
        if self.shared.visible.swap(visible, Ordering::Relaxed) != visible {
            self.wake();
        }
    }

    fn wake(&self) {
        if let Some(worker) = self.thread.as_ref() {
            worker.thread().unpark();
        }
    }

    pub fn cancel(&self) {
        self.shared.stop.cancel();
        self.wake();
    }

    /// Called off the UI thread after the session has been invalidated.
    pub fn shutdown(mut self) -> Result<(), Error> {
        self.join()
    }

    fn join(&mut self) -> Result<(), Error> {
        if let Some(worker) = self.thread.take() {
            self.shared.stop.cancel();
            worker.thread().unpark();
            worker.join().map_err(|_| Error::Worker)?;
        }
        Ok(())
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        let _ = self.join();
    }
}
