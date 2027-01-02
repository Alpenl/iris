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
    pub(super) target_ns: Option<i64>,
    pub(super) sync: bool,
}

enum Backend {
    Software(SoftwareRenderer),
    #[cfg(target_os = "macos")]
    Surface(MacRenderer),
}

macro_rules! backend_call {
    ($b:expr, $m:ident $(, $arg:expr)*) => {
        match $b {
            Backend::Software(r) => r.$m($($arg),*),
            #[cfg(target_os = "macos")]
            Backend::Surface(r) => r.$m($($arg),*),
        }
    };
}

impl Backend {
    fn new(handle: RenderHandle, output: VideoOutput) -> Result<Self, Error> {
        #[cfg(target_os = "macos")]
        if matches!(output, VideoOutput::PreferSurface)
            && let Ok(renderer) = MacRenderer::new(handle.clone())
        {
            return Ok(Self::Surface(renderer));
        }
        #[cfg(not(target_os = "macos"))]
        let _ = output;
        SoftwareRenderer::new(handle)
            .map(Self::Software)
            .map_err(|_| Error::Render)
    }

    fn error(&self) -> Error {
        match self {
            Self::Software(_) => Error::Render,
            #[cfg(target_os = "macos")]
            Self::Surface(_) => Error::Surface,
        }
    }
}

impl Renderer {
    pub(super) fn new(handle: RenderHandle, output: VideoOutput) -> Result<Self, Error> {
        let mut backend = Backend::new(handle, output)?;
        let pump = thread::current();
        backend_call!(&mut backend, set_update_callback, move || pump.unpark());
        Ok(Self {
            backend,
            blocked_since: None,
            decoded: false,
            sync: false,
            target_ns: None,
        })
    }

    pub(super) fn load(&self, client: &iris_mpv::Mpv, path: &str) -> Result<(), Error> {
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
        let err = self.backend.error();
        let changed = backend_call!(&mut self.backend, update);
        self.target_ns = None;
        if changed && (self.sync || !self.decoded) {
            self.target_ns =
                backend_call!(&mut self.backend, next_video_target_ns).map_err(|_| err)?;
            self.decoded |= self.target_ns.is_some();
        }
        let blocked_since = self.blocked_since.take();
        if self.decoded
            && (changed || redraw || blocked_since.is_some())
            && let Some((width, height)) = size
        {
            match &mut self.backend {
                Backend::Software(r) => {
                    let bgra = r.render(width, height).map_err(|_| Error::Render)?;
                    return Ok(Some(Frame::Bgra {
                        width,
                        height,
                        bgra,
                    }));
                }
                #[cfg(target_os = "macos")]
                Backend::Surface(r) => match r.render(width, height).map_err(|_| Error::Surface)? {
                    Some(frame) => return Ok(Some(Frame::Surface(frame))),
                    None => {
                        let start = blocked_since.unwrap_or(_now);
                        if _now.duration_since(start) >= std::time::Duration::from_secs(15) {
                            return Err(Error::Surface);
                        }
                        self.blocked_since = Some(start);
                    }
                },
            }
        }
        if changed {
            backend_call!(&mut self.backend, skip_frame).map_err(|_| err)?;
        }
        Ok(None)
    }
}
