//! Install exactly one renderer on the media worker. A surface is preferred
//! only when the window has attached an actual native presentation endpoint.
use crate::{Error, Frame, VideoOutput};
#[cfg(target_os = "macos")]
use iris_mpv::render::MacRenderer;
use iris_mpv::render::{RenderHandle, SoftwareRenderer};
use std::{thread, time::Instant};

pub(super) struct Renderer {
    backend: Backend,
    blocked_since: Option<Instant>,
    decoded: bool,
}

enum Backend {
    Software(SoftwareRenderer),
    #[cfg(target_os = "macos")]
    Surface(MacRenderer),
}

impl Backend {
    fn new(handle: RenderHandle, output: VideoOutput) -> Result<Self, Error> {
        match output {
            VideoOutput::Software => {}
            #[cfg(target_os = "macos")]
            VideoOutput::PreferSurface => {
                if let Ok(renderer) = MacRenderer::new(handle.clone()) {
                    return Ok(Self::Surface(renderer));
                }
            }
        }
        SoftwareRenderer::new(handle)
            .map(Self::Software)
            .map_err(|_| Error::Render)
    }
}

impl Renderer {
    pub(super) fn new(handle: RenderHandle, output: VideoOutput) -> Result<Self, Error> {
        let mut backend = Backend::new(handle, output)?;
        let pump = thread::current();
        let wake = move || pump.unpark();
        match &mut backend {
            Backend::Software(renderer) => renderer.set_update_callback(wake),
            #[cfg(target_os = "macos")]
            Backend::Surface(renderer) => renderer.set_update_callback(wake),
        }
        Ok(Self {
            backend,
            blocked_since: None,
            decoded: false,
        })
    }

    pub(super) fn load(&self, client: &iris_mpv::Mpv, path: &str) -> Result<(), Error> {
        // Keep the software path independent of hardware decoding. Attach
        // this option only after the native context and its FBO have passed
        // preflight. Unaccelerated codecs can still fall back inside mpv.
        let command: &[&str] = match self.backend {
            Backend::Software(_) => &["loadfile", path, "replace"],
            #[cfg(target_os = "macos")]
            Backend::Surface(_) => &["loadfile", path, "replace", "-1", "hwdec=videotoolbox"],
        };
        client
            .command_with_reply(1, command)
            .map_err(|_| Error::Open)
    }

    pub(super) fn limit(&self) -> (u32, u32) {
        match self.backend {
            Backend::Software(_) => (1280, 720),
            #[cfg(target_os = "macos")]
            Backend::Surface(_) => (3840, 2160),
        }
    }

    pub(super) fn software(&self) -> bool {
        matches!(self.backend, Backend::Software(_))
    }

    pub(super) fn pending(&self) -> bool {
        self.blocked_since.is_some()
    }

    pub(super) fn present(
        &mut self,
        size: Option<(u32, u32)>,
        redraw: bool,
        _now: Instant,
    ) -> Result<Option<Frame>, Error> {
        let changed = match &mut self.backend {
            Backend::Software(renderer) => renderer.update(),
            #[cfg(target_os = "macos")]
            Backend::Surface(renderer) => renderer.update(),
        };
        // A resize, empty redraw or configured video output can precede
        // the first decoded picture. Remember a real picture even if it
        // was skipped while hidden or while waiting for its geometry.
        if changed && !self.decoded {
            self.decoded = match &mut self.backend {
                Backend::Software(renderer) => {
                    renderer.next_is_video().map_err(|_| Error::Render)?
                }
                #[cfg(target_os = "macos")]
                Backend::Surface(renderer) => {
                    renderer.next_is_video().map_err(|_| Error::Surface)?
                }
            };
        }
        let blocked_since = self.blocked_since.take();
        let requested = self.decoded && (changed || redraw || blocked_since.is_some());
        if requested && let Some((width, height)) = size {
            match &mut self.backend {
                Backend::Software(renderer) => {
                    let bgra = renderer.render(width, height).map_err(|_| Error::Render)?;
                    return Ok(Some(Frame::Bgra {
                        width,
                        height,
                        bgra,
                    }));
                }
                #[cfg(target_os = "macos")]
                Backend::Surface(renderer) => {
                    match renderer.render(width, height).map_err(|_| Error::Surface)? {
                        Some(frame) => return Ok(Some(Frame::Surface(frame))),
                        None => {
                            // CA may retain a surface after its last application
                            // lease. Bound retries for a stalled compositor. A
                            // hidden view or successful draw resets the clock.
                            let start = blocked_since.unwrap_or(_now);
                            if _now.duration_since(start) >= std::time::Duration::from_secs(15) {
                                return Err(Error::Surface);
                            }
                            self.blocked_since = Some(start);
                        }
                    }
                }
            }
        }
        if changed {
            match &mut self.backend {
                Backend::Software(renderer) => renderer.skip_frame().map_err(|_| Error::Render)?,
                #[cfg(target_os = "macos")]
                Backend::Surface(renderer) => renderer.skip_frame().map_err(|_| Error::Surface)?,
            }
        }
        Ok(None)
    }
}
