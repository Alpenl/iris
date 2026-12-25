//! Iris owns the lower DirectComposition target of the GPUI window.
//! Chrome and media move, resize and switch desktops with that one HWND.
//! Only the render worker touches its immediate context and mpv render API.

mod photo;

use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::{VideoReset, VideoSurfaceBackend};
use anyhow::{Context, Result};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use iris_core::logging::{self, EventLevel};
use iris_core::player::{ActiveVideoTrack, VideoRecoveryHandle};
use iris_mpv::render::{RenderContext, RenderHandle};
use windows::Win32::{
    Foundation::{HMODULE, HWND, RECT},
    Graphics::{
        Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1},
        Direct3D11::{
            D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG,
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
            ID3D11DeviceContext, ID3D11Multithread, ID3D11RenderTargetView, ID3D11Texture2D,
        },
        DirectComposition::{
            DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, DCOMPOSITION_BORDER_MODE_HARD,
            DCompositionCreateDevice, IDCompositionClip, IDCompositionDevice,
            IDCompositionScaleTransform, IDCompositionTarget, IDCompositionTransform,
            IDCompositionVisual,
        },
        Dwm::DwmFlush,
        Dxgi::{
            Common::*, DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
            DXGI_ERROR_DRIVER_INTERNAL_ERROR, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
            DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice,
            IDXGIFactory2, IDXGISwapChain1,
        },
    },
    System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
    UI::WindowsAndMessaging::{GetClientRect, IsIconic},
};
use windows::core::Interface;

const MONITOR_POLL_INTERVAL: Duration = Duration::from_millis(500);
const VID_CAPTURE_TIMEOUT: Duration = Duration::from_millis(150);
const MAX_TEXTURE_DIM: f64 = 16_384.;

// A still can outlive the last mpv or window event. Keep the existing error
// retry cadence, and let minimized, detached, and idle video block cleanly.
fn render_timeout(retry: bool, photo: bool, elapsed: Duration) -> Option<Duration> {
    if retry {
        Some(Duration::from_millis(100))
    } else if photo {
        Some(MONITOR_POLL_INTERVAL.saturating_sub(elapsed))
    } else {
        None
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Layout {
    rect: [f64; 4],
    scale: f64,
    video_size: Option<(f32, f32)>,
    client_size: Option<(u32, u32)>,
    monitor_check: u64,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    force_reset: bool,
    stopped: bool,
}

impl Layout {
    fn same_frame(self, other: &Self) -> bool {
        self.rect == other.rect
            && self.scale == other.scale
            && self.video_size == other.video_size
            && self.client_size == other.client_size
    }

    /// When the video occupies the entire client, Win32 already knows its
    /// exact physical bounds. With a dock, sidebar or photo pane only GPUI
    /// can determine the viewport, so keep that measurement intact.
    fn resize_client(&mut self, size: (u32, u32)) -> bool {
        let Some((width, height)) = self.client_size else {
            return false;
        };
        let [x, y, w, h] = self.rect;
        if self.stopped
            || self.video_size.is_none()
            || size.0 == 0
            || size.1 == 0
            || (width, height) == size
            || x != 0.
            || y != 0.
            || (w * self.scale).round() != f64::from(width)
            || (h * self.scale).round() != f64::from(height)
        {
            return false;
        }
        self.rect = [
            0.,
            0.,
            f64::from(size.0) / self.scale,
            f64::from(size.1) / self.scale,
        ];
        self.client_size = Some(size);
        true
    }

    fn can_refit(self, committed: PresentedFrame, latest: &Self) -> bool {
        // A frame drained by mpv while a native photo is on screen is not
        // necessarily attached to the visual. Only refit published content.
        !latest.stopped
            && self.same_frame(latest)
            && self.video_size.is_some()
            && committed.video_size() == self.video_size
    }

    fn discard_if_superseded(self, latest: &Self, committed: &mut PresentedFrame) -> bool {
        if !latest.stopped && self.same_frame(latest) {
            return false;
        }
        // The discarded chain may hold mpv's only new frame. Even if the
        // requested size returned to the previously committed A (A→B→A),
        // the next wake must redraw mpv's retained frame, not confirm A.
        // The bound buffer itself is still a valid scaling source for C.
        *committed = committed.retained();
        true
    }
}

/// Only an exact frame can skip drawing. During a burst of resizes, the
/// retained source stays bound even if several replacements become obsolete.
#[derive(Clone, Copy)]
enum PresentedFrame {
    Empty,
    Retained((f32, f32)),
    Exact(Layout),
}

impl PresentedFrame {
    fn video_size(self) -> Option<(f32, f32)> {
        match self {
            Self::Empty => None,
            Self::Retained(size) => Some(size),
            Self::Exact(layout) => layout.video_size,
        }
    }

    fn retained(self) -> Self {
        self.video_size().map_or(Self::Empty, Self::Retained)
    }

    fn matches(self, layout: &Layout) -> bool {
        matches!(self, Self::Exact(previous) if previous.same_frame(layout))
    }
}

pub(super) struct WinVideoSurface {
    layout: Arc<Mutex<Layout>>,
    photos: Arc<Mutex<photo::Requests>>,
    wake: mpsc::SyncSender<()>,
    worker: Option<JoinHandle<()>>,
    host: Option<crate::platform::WinVideoHost>,
    last_monitor_check: Instant,
}

struct RenderWorker {
    top_hwnd: HWND,
    mpv: RenderHandle,
    recovery: VideoRecoveryHandle,
    wake: mpsc::SyncSender<()>,
    shared: Arc<Mutex<Layout>>,
    pending: Arc<Mutex<photo::Requests>>,
    rx: mpsc::Receiver<()>,
    reset_tx: UnboundedSender<VideoReset>,
    profile: DisplayProfile,
    current_monitor: isize,
    checked: Instant,
    last_check_gen: u64,
    retry_frame: bool,
    minimized: bool,
    logged_frame_error: bool,
    consecutive_frame_errors: u32,
}

impl RenderWorker {
    fn run(mut self, ready_tx: mpsc::SyncSender<Result<()>>) {
        // COM and every D3D/render resource remain on this thread.
        // SAFETY: Initializes an MTA COM apartment on this dedicated render worker thread;
        // paired with `CoUninitialize` before exit when `is_ok()`.
        let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        // SAFETY: Runs on the sole render worker thread with COM initialized and a live `top_hwnd`.
        let initial = unsafe { Renderer::new(self.top_hwnd, self.mpv.clone(), self.wake.clone()) };
        match initial {
            Ok(renderer) => {
                let _ = ready_tx.send(Ok(()));
                self.event_loop(renderer);
            }
            Err(err) => {
                let _ = ready_tx.send(Err(err));
            }
        }
        if initialized {
            // SAFETY: Balances the successful `CoInitializeEx` above after `Renderer` has dropped.
            unsafe { CoUninitialize() };
        }
    }

    fn event_loop(&mut self, mut renderer: Renderer) {
        loop {
            let photo_visible =
                renderer.photos.is_some() && renderer.visual_attached && !self.minimized;
            if !self.wait_for_wake(photo_visible) {
                break;
            }
            let layout = self.take_layout();
            if layout.stopped {
                break;
            }
            // SAFETY: `self.top_hwnd` is kept alive by `WinVideoSurface::host` until after worker join.
            self.minimized = unsafe { IsIconic(self.top_hwnd).as_bool() };
            let photo_visible =
                renderer.photos.is_some() && renderer.visual_attached && !self.minimized;
            self.refresh_monitor_profile(&layout, photo_visible);
            match self.draw_frame(&mut renderer, layout) {
                Ok(()) => {
                    self.retry_frame = false;
                    self.logged_frame_error = false;
                    self.consecutive_frame_errors = 0;
                }
                Err(err)
                    if is_device_lost(&err, &renderer._device)
                        || self.consecutive_frame_errors >= 2 =>
                {
                    let Some(rebuilt) = self.recover_surface(renderer, &err) else {
                        break;
                    };
                    renderer = rebuilt;
                }
                Err(err) => self.record_frame_error(&mut renderer, &err),
            }
        }
    }

    fn wait_for_wake(&self, photo_visible: bool) -> bool {
        let Some(timeout) = render_timeout(self.retry_frame, photo_visible, self.checked.elapsed())
        else {
            return self.rx.recv().is_ok();
        };
        !matches!(
            self.rx.recv_timeout(timeout),
            Err(mpsc::RecvTimeoutError::Disconnected)
        )
    }

    fn take_layout(&self) -> Layout {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        {
            let mut g = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            let s = *g;
            g.force_reset = false;
            s
        }
        #[cfg(not(any(debug_assertions, feature = "devtools")))]
        {
            *self.shared.lock().unwrap_or_else(PoisonError::into_inner)
        }
    }

    fn refresh_monitor_profile(&mut self, layout: &Layout, photo_visible: bool) {
        let due = self.checked.elapsed() >= MONITOR_POLL_INTERVAL;
        if layout.monitor_check == self.last_check_gen && !(due && photo_visible) {
            return;
        }
        self.last_check_gen = layout.monitor_check;
        let monitor = monitor_of(self.top_hwnd);
        if due || monitor != self.current_monitor {
            self.current_monitor = monitor;
            self.profile.refresh(monitor, &self.mpv);
            self.checked = Instant::now();
        }
    }

    fn draw_frame(&self, renderer: &mut Renderer, layout: Layout) -> Result<()> {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        if layout.force_reset {
            return Err(windows::core::Error::from(DXGI_ERROR_DEVICE_REMOVED).into());
        }
        // SAFETY: Only this render worker thread accesses `renderer`'s D3D11/DComp/mpv resources.
        unsafe {
            renderer.draw(
                layout,
                self.minimized,
                &self.pending,
                self.profile.srgb,
                &self.reset_tx,
                &self.shared,
            )
        }
    }

    fn recover_surface(&mut self, renderer: Renderer, err: &anyhow::Error) -> Option<Renderer> {
        let lost = is_device_lost(err, &renderer._device);
        let err_str = format!("{err:#}");
        let count_str = self.consecutive_frame_errors.to_string();
        logging::event_kv(
            EventLevel::Warn,
            "video",
            if lost {
                "device_lost"
            } else {
                "surface_rebuild"
            },
            &[
                ("backend", "d3d11"),
                ("consecutive_errors", &count_str),
                ("error", &err_str),
            ],
        );
        let saved_vid = capture_active_vid(
            &renderer.render,
            &self.recovery,
            &self.wake,
            &self.shared,
            &self.rx,
        );
        drop(renderer);
        let rebuilt =
            rebuild_renderer(self.top_hwnd, &self.mpv, &self.wake, &self.shared, &self.rx)?;
        self.current_monitor = monitor_of(self.top_hwnd);
        self.profile.queued = None;
        self.profile.refresh(self.current_monitor, &self.mpv);
        self.checked = Instant::now();
        let restored_vid = restore_active_vid(&self.recovery, saved_vid);
        logging::event_kv(
            EventLevel::Info,
            "video",
            "surface_rebuilt",
            &[("backend", "d3d11")],
        );
        let _ = self.reset_tx.unbounded_send(VideoReset {
            restored_vid,
            photo_failed: false,
        });
        self.retry_frame = false;
        self.logged_frame_error = false;
        self.consecutive_frame_errors = 0;
        let _ = self.wake.try_send(());
        Some(rebuilt)
    }

    fn record_frame_error(&mut self, renderer: &mut Renderer, err: &anyhow::Error) {
        if !self.logged_frame_error {
            let err_str = format!("{err:#}");
            logging::event_kv(
                EventLevel::Warn,
                "video",
                "frame_error",
                &[("backend", "d3d11"), ("error", &err_str)],
            );
            self.logged_frame_error = true;
        }
        self.consecutive_frame_errors = self.consecutive_frame_errors.saturating_add(1);
        renderer.presented = PresentedFrame::Empty;
        self.retry_frame = true;
    }
}

fn restore_active_vid(recovery: &VideoRecoveryHandle, saved_vid: Option<ActiveVideoTrack>) -> bool {
    let Some(track) = saved_vid else {
        return false;
    };
    match recovery.restore_vid(track) {
        Ok(restored) => restored,
        Err(err) => {
            log::warn!("queuing video track recovery: {err}");
            false
        }
    }
}

impl VideoSurfaceBackend for WinVideoSurface {
    fn attach(
        window: &gpui::Window,
        mpv: RenderHandle,
        recovery: VideoRecoveryHandle,
    ) -> Result<(Self, UnboundedReceiver<VideoReset>)> {
        let raw_scale = window.scale_factor() as f64;
        let scale = if raw_scale.is_finite() && raw_scale > 0. {
            raw_scale
        } else {
            1.
        };
        let layout = Arc::new(Mutex::new(Layout {
            rect: [0., 0., 1., 1.],
            scale,
            video_size: None,
            client_size: None,
            monitor_check: 0,
            #[cfg(any(debug_assertions, feature = "devtools"))]
            force_reset: false,
            stopped: false,
        }));
        let (wake, rx) = mpsc::sync_channel(1);
        let host = crate::platform::WinVideoHost::attach(window, {
            let layout = layout.clone();
            let wake = wake.clone();
            move |size, restored| {
                let resized = layout
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .resize_client(size);
                if resized || restored {
                    let _ = wake.try_send(());
                }
            }
        })
        .context("attaching Windows media to the GPUI window")?;
        let top_hwnd_raw = host.hwnd().0 as isize;
        // SDR output; use the monitor's ICC when one is installed. HDR/EDR is
        // intentionally not inferred from a 10-bit source or an HDR desktop.
        mpv.set_display_color_target("bt.709", "srgb")?;
        let initial_monitor = monitor_of(HWND(top_hwnd_raw as *mut _));
        let mut profile = DisplayProfile::default();
        profile.refresh(initial_monitor, &mpv);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let (reset_tx, reset_rx) = unbounded();
        let photos = Arc::new(Mutex::new(photo::Requests::default()));
        let shared = layout.clone();
        let pending = photos.clone();
        let worker_wake = wake.clone();
        let worker =
            iris_base::rt::spawn_thread(iris_base::rt::ThreadRole::VideoSurface, move || {
                RenderWorker {
                    top_hwnd: HWND(top_hwnd_raw as *mut _),
                    mpv,
                    recovery,
                    wake: worker_wake,
                    shared,
                    pending,
                    rx,
                    reset_tx,
                    profile,
                    current_monitor: initial_monitor,
                    checked: Instant::now(),
                    last_check_gen: 0,
                    retry_frame: false,
                    minimized: false,
                    logged_frame_error: false,
                    consecutive_frame_errors: 0,
                }
                .run(ready_tx);
            })?;
        match ready_rx
            .recv()
            .context("video initialization thread ended")?
        {
            Ok(()) => Ok((
                Self {
                    layout,
                    photos,
                    wake,
                    worker: Some(worker),
                    host: Some(host),
                    last_monitor_check: Instant::now(),
                },
                reset_rx,
            )),
            Err(e) => {
                let _ = worker.join();
                drop(host);
                Err(e)
            }
        }
    }

    fn set_photos(&mut self, planes: &[super::PhotoPlane]) -> bool {
        let (accepted, changed) = self
            .photos
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .update(planes);
        if changed && accepted && !planes.is_empty() {
            // A new still may arrive long after the last window event.
            self.request_monitor_check();
        }
        if changed
            && matches!(
                self.wake.try_send(()),
                Err(mpsc::TrySendError::Disconnected(()))
            )
        {
            return false;
        }
        accepted
            && self
                .worker
                .as_ref()
                .is_some_and(|worker| !worker.is_finished())
    }

    fn awaiting_photo_present(&self, generation: u64) -> bool {
        if self
            .worker
            .as_ref()
            .is_none_or(|worker| worker.is_finished())
        {
            return false;
        }
        let mut photos = self.photos.lock().unwrap_or_else(PoisonError::into_inner);
        if photos.request_mpv(generation) {
            self.request_redraw();
        }
        photos.awaiting_present
    }

    fn request_redraw(&self) {
        let _ = self.wake.try_send(());
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    fn debug_force_device_reset(&self) -> bool {
        self.layout
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .force_reset = true;
        self.request_redraw();
        true
    }

    fn set_frame(&mut self, rect: [f64; 4], scale: Option<f64>, video_size: Option<(f32, f32)>) {
        // A render callback may run between the native resize and GPUI layout.
        // Clamping the previous layout to the new HWND would shrink the video
        // one frame early on restore. Capture the clip with the UI measurement.
        let client_size = self
            .host
            .as_ref()
            .and_then(|host| client_pixel_size(host.hwnd()));
        let mut layout = self.layout.lock().unwrap_or_else(PoisonError::into_inner);
        layout.rect = rect;
        layout.client_size = client_size;
        layout.video_size = video_size;
        if let Some(scale) = scale
            && scale.is_finite()
            && scale > 0.
            && scale != layout.scale
        {
            layout.scale = scale;
            layout.monitor_check = layout.monitor_check.wrapping_add(1);
            self.last_monitor_check = Instant::now();
        }
        drop(layout);
        self.request_redraw();
    }

    fn sync_display(&mut self, _scale: f64) {
        // Window events can precede layout. Refresh ICC without changing
        // the scale of a viewport sampled on the previous display.
        if self.request_monitor_check() {
            self.request_redraw();
        }
    }
}

impl WinVideoSurface {
    fn request_monitor_check(&mut self) -> bool {
        if self.last_monitor_check.elapsed() < MONITOR_POLL_INTERVAL {
            return false;
        }
        self.last_monitor_check = Instant::now();
        let mut layout = self.layout.lock().unwrap_or_else(PoisonError::into_inner);
        layout.monitor_check = layout.monitor_check.wrapping_add(1);
        true
    }

    fn shutdown(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.layout
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .stopped = true;
            self.request_redraw();
            if worker.join().is_err() {
                log::error!("video worker panicked");
            }
        }
        // Release the subclass only after the renderer drops its DComp target.
        self.host.take();
    }
}

impl Drop for WinVideoSurface {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn capture_active_vid(
    render: &RenderContext,
    recovery: &VideoRecoveryHandle,
    wake: &mpsc::SyncSender<()>,
    layout: &Mutex<Layout>,
    rx: &mpsc::Receiver<()>,
) -> Option<ActiveVideoTrack> {
    let reply = match recovery.request_active_vid(wake.clone()) {
        Ok(Some(reply)) => reply,
        Ok(None) => return None,
        Err(e) => {
            log::warn!("queuing video track query: {e}");
            return None;
        }
    };
    let deadline = Instant::now() + VID_CAPTURE_TIMEOUT;
    loop {
        if layout
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stopped
        {
            return None;
        }
        match reply.try_recv() {
            Ok(track) => return track,
            Err(mpsc::TryRecvError::Disconnected) => return None,
            Err(mpsc::TryRecvError::Empty) => {}
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            log::warn!("timed out waiting for active video track before surface rebuild");
            return None;
        }
        // The core may need this context before it can answer the query.
        if let Err(e) = skip_render_update(render) {
            log::warn!("servicing lost video device: {e}");
        }
        match rx.recv_timeout(remaining) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
        }
    }
}

fn skip_render_update(render: &RenderContext) -> iris_mpv::Result<bool> {
    // SAFETY: This is D3D11, on the only thread that uses this render context.
    if unsafe { render.update() } & RenderContext::UPDATE_FRAME == 0 {
        return Ok(false);
    }
    unsafe { render.skip_frame()? };
    render.report_swap();
    Ok(true)
}

/// Present queues work. DComp can commit the visual while the GPU is still
/// drawing the first replacement buffer. Fence only the render device on
/// a chain change or photo handoff. Steady video never waits on this event.
fn wait_for_render(device: &ID3D11Device) -> Result<()> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows::Win32::{Foundation::HANDLE, Graphics::Dxgi::IDXGIDevice2};
    use windows_sys::Win32::{
        Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::{CreateEventW, WaitForSingleObject},
    };

    let dxgi: IDXGIDevice2 = device.cast()?;
    // SAFETY: The worker owns the unnamed event. No layout or request
    // locks are held while waiting. A device removal also signals the event.
    unsafe {
        let event = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null());
        if event.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let event = OwnedHandle::from_raw_handle(event);
        dxgi.EnqueueSetEvent(HANDLE(event.as_raw_handle()))?;
        // Bound worker shutdown on a stalled device. Leave the handoff
        // pending for normal frame recovery if rendering has not finished.
        match WaitForSingleObject(event.as_raw_handle(), 2000) {
            WAIT_OBJECT_0 => device.GetDeviceRemovedReason()?,
            WAIT_TIMEOUT => anyhow::bail!("GPU work timed out"),
            _ => return Err(std::io::Error::last_os_error().into()),
        }
    }
    Ok(())
}

fn rebuild_renderer(
    top_hwnd: HWND,
    mpv: &RenderHandle,
    wake: &mpsc::SyncSender<()>,
    layout: &Mutex<Layout>,
    rx: &mpsc::Receiver<()>,
) -> Option<Renderer> {
    let mut delay = Duration::from_millis(50);
    loop {
        let deadline = Instant::now() + delay;
        loop {
            if layout
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .stopped
            {
                return None;
            }
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
                Ok(()) if Instant::now() >= deadline => break,
                Ok(()) => {}
            }
        }
        if layout
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stopped
        {
            return None;
        }
        // SAFETY: Runs on the sole render worker thread after dropping the previous `Renderer`.
        match unsafe { Renderer::new(top_hwnd, mpv.clone(), wake.clone()) } {
            Ok(renderer) => return Some(renderer),
            Err(e) => log::warn!("recreating D3D11 surface failed: {e:#}"),
        }
        delay = (delay * 2).min(Duration::from_secs(2));
    }
}

fn is_device_lost(err: &anyhow::Error, device: &ID3D11Device) -> bool {
    // SAFETY: `device` is a live `ID3D11Device` owned by the render worker thread.
    if unsafe { device.GetDeviceRemovedReason() }.is_err() {
        return true;
    }
    err.downcast_ref::<windows::core::Error>().is_some_and(|e| {
        let code = e.code();
        matches!(
            code,
            DXGI_ERROR_DEVICE_REMOVED
                | DXGI_ERROR_DEVICE_RESET
                | DXGI_ERROR_DEVICE_HUNG
                | DXGI_ERROR_DRIVER_INTERNAL_ERROR
        )
    })
}

fn monitor_of(hwnd: HWND) -> isize {
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    // SAFETY: `MonitorFromWindow` is thread-safe and handles invalid/stale HWNDs by falling back.
    unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) }.0 as isize
}

struct Renderer {
    render: RenderContext,
    swap: IDXGISwapChain1,
    factory: IDXGIFactory2,
    comp: IDCompositionDevice,
    target: IDCompositionTarget,
    _root_visual: IDCompositionVisual,
    _backdrop_visual: IDCompositionVisual,
    _backdrop_scale: IDCompositionScaleTransform,
    _backdrop_swap: IDXGISwapChain1,
    visual: IDCompositionVisual,
    // Keeping both objects is intentional: this is not GPUI's device/context.
    _device: ID3D11Device,
    _context: ID3D11DeviceContext,
    presented: PresentedFrame,
    photos: Option<photo::Scene>,
    size: (u32, u32),
    has_frame: bool,
    visual_attached: bool,
}

/// Creation flags tried in order for the shared D3D11 + DirectComposition + D3D11VA device.
///
/// Objective Windows D3D11VA requirement: sharing an `ID3D11Device` with mpv/FFmpeg's
/// `ID3D11VideoDevice` (`d3d11va`) requires `D3D11_CREATE_DEVICE_VIDEO_SUPPORT` alongside
/// `D3D11_CREATE_DEVICE_BGRA_SUPPORT` (matching mpv `video/d3d.c` and FFmpeg
/// `hwcontext_d3d11va.c`) so WDDM drivers synchronize video decode surfaces with 3D sampling.
/// Falls back to `BGRA_SUPPORT` alone on legacy/virtual adapters that reject video support.
const fn d3d11_device_flag_attempts() -> [D3D11_CREATE_DEVICE_FLAG; 2] {
    [
        D3D11_CREATE_DEVICE_FLAG(
            D3D11_CREATE_DEVICE_BGRA_SUPPORT.0 | D3D11_CREATE_DEVICE_VIDEO_SUPPORT.0,
        ),
        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    ]
}

unsafe fn create_d3d11_video_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    const LEVELS: [windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL; 2] =
        [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    let attempts = d3d11_device_flag_attempts();
    let mut last_err = None;
    for (idx, flags) in attempts.into_iter().enumerate() {
        let (mut device, mut context) = (None, None);
        // SAFETY: Runs on the render worker thread with COM initialized; out-pointers are stack storage.
        let res = unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                flags,
                Some(&LEVELS),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        match res {
            Ok(()) => {
                let device = device.context("D3D11 device missing")?;
                let context = context.context("D3D11 context missing")?;
                // Enable multithread protection immediately before DirectComposition / swapchain /
                // mpv `d3d11va` decoder threads share the immediate context across threads (#391).
                if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                    // SAFETY: `mt` is queried from the live `device` owned by this thread.
                    unsafe {
                        let _ = mt.SetMultithreadProtected(true);
                    }
                }
                return Ok((device, context));
            }
            Err(err) => {
                if idx == 0 {
                    log::warn!(
                        "D3D11CreateDevice with VIDEO_SUPPORT failed ({err}); retrying with BGRA_SUPPORT only"
                    );
                }
                last_err = Some(err);
            }
        }
    }
    Err(last_err
        .map(anyhow::Error::from)
        .unwrap_or_else(|| anyhow::anyhow!("D3D11CreateDevice failed")))
}

impl Renderer {
    unsafe fn new(top_hwnd: HWND, mpv: RenderHandle, wake: mpsc::SyncSender<()>) -> Result<Self> {
        // SAFETY: Runs on the render worker thread with COM initialized.
        let (device, context) = unsafe { create_d3d11_video_device()? };
        let dxgi: IDXGIDevice = device.cast()?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: 1,
            Height: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 3,
            Scaling: DXGI_SCALING_STRETCH,
            // CreateSwapChainForComposition requires flip sequential. Preserve
            // the last displayed buffer while another chain replaces it.
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            ..Default::default()
        };
        // Full-client opaque black backdrop below `visual` so `WS_EX_NOREDIRECTIONBITMAP`
        // never reveals the desktop through subpixel seams or while resizing `swap`.
        let backdrop_desc = DXGI_SWAP_CHAIN_DESC1 {
            BufferCount: 2,
            ..desc
        };
        let (
            factory,
            swap,
            backdrop_swap,
            comp,
            target,
            root_visual,
            backdrop_visual,
            backdrop_scale,
            visual,
        ) =
            // SAFETY: All DXGI/D3D11/DirectComposition COM objects are created on and remain
            // exclusively on this render worker thread; `top_hwnd` is kept alive by `WinVideoSurface::host`.
            unsafe {
            let adapter = dxgi.GetAdapter()?;
            let factory: IDXGIFactory2 = adapter.GetParent()?;
            let swap = factory.CreateSwapChainForComposition(&device, &desc, None)?;
            clear_swap_black(&device, &context, &swap)?;
            let backdrop_swap =
                factory.CreateSwapChainForComposition(&device, &backdrop_desc, None)?;
            clear_swap_black(&device, &context, &backdrop_swap)?;
            let comp: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
            let target = comp.CreateTargetForHwnd(top_hwnd, false)?;
            let root_visual = comp.CreateVisual()?;
            let backdrop_visual = comp.CreateVisual()?;
            let backdrop_scale = comp.CreateScaleTransform()?;
            let visual = comp.CreateVisual()?;
            backdrop_scale.SetScaleX2(MAX_TEXTURE_DIM as f32)?;
            backdrop_scale.SetScaleY2(MAX_TEXTURE_DIM as f32)?;
            let backdrop_transform: &IDCompositionTransform = &backdrop_scale;
            backdrop_visual.SetBitmapInterpolationMode(
                DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            )?;
            backdrop_visual.SetBorderMode(DCOMPOSITION_BORDER_MODE_HARD)?;
            backdrop_visual.SetTransform(backdrop_transform)?;
            backdrop_visual.SetContent(&backdrop_swap)?;
            visual.SetContent(&swap)?;
            root_visual.AddVisual(&backdrop_visual, false, None)?;
            root_visual.AddVisual(&visual, true, &backdrop_visual)?;
            target.SetRoot(&root_visual)?;
            comp.Commit()?;
            (
                factory,
                swap,
                backdrop_swap,
                comp,
                target,
                root_visual,
                backdrop_visual,
                backdrop_scale,
                visual,
            )
        };
        // SAFETY: `device` is a valid `ID3D11Device` retained in `Self::_device` past `Self::render`'s drop.
        let mut render = unsafe { RenderContext::new_d3d11(mpv, device.as_raw()) }
            .context("creating mpv D3D11 render context (requires a D3D11-enabled libmpv)")?;
        render.set_update_callback(move || {
            let _ = wake.try_send(());
        });
        logging::event_kv(
            EventLevel::Info,
            "video",
            "surface_attached",
            &[("backend", "d3d11")],
        );
        Ok(Self {
            render,
            swap,
            factory,
            comp,
            target,
            _root_visual: root_visual,
            _backdrop_visual: backdrop_visual,
            _backdrop_scale: backdrop_scale,
            _backdrop_swap: backdrop_swap,
            visual,
            _device: device,
            _context: context,
            presented: PresentedFrame::Empty,
            photos: None,
            size: (1, 1),
            has_frame: false,
            visual_attached: true,
        })
    }

    unsafe fn detach_visual(&mut self) -> Result<()> {
        if self.visual_attached {
            // SAFETY: Only this render worker owns the DComp device and visual tree.
            // Detach only `self.visual`, preserving `_backdrop_visual` underneath.
            unsafe {
                self._root_visual.RemoveVisual(&self.visual)?;
                self.visual_attached = false;
                self.comp.Commit()?;
            }
        }
        Ok(())
    }

    pub(super) unsafe fn attach_visual(&mut self, commit: bool) -> Result<()> {
        if !self.visual_attached {
            // SAFETY: Only this render worker owns the DComp device and visual tree.
            unsafe {
                self._root_visual
                    .AddVisual(&self.visual, true, &self._backdrop_visual)?;
                self.visual_attached = true;
                if commit {
                    self.comp.Commit()?;
                }
            }
        }
        Ok(())
    }

    unsafe fn draw(
        &mut self,
        layout: Layout,
        minimized: bool,
        pending: &Mutex<photo::Requests>,
        srgb: bool,
        reset: &UnboundedSender<VideoReset>,
        latest: &Mutex<Layout>,
    ) -> Result<()> {
        let valid_geometry = layout.rect.iter().all(|v| v.is_finite())
            && layout.scale.is_finite()
            && layout.scale > 0.
            && layout.rect[2] > 0.
            && layout.rect[3] > 0.;
        if !valid_geometry || minimized {
            if !valid_geometry {
                // Hide stale video/photo content behind non-player custom workbench
                // pages while preserving the opaque black `_backdrop_visual`.
                // SAFETY: Only this render worker owns the DComp visual tree.
                unsafe { self.detach_visual()? };
                self.presented = PresentedFrame::Empty;
            } else {
                // Minimizing leaves the visual bound. It can still cover a
                // resize on restore, even if mpv has paused in the meantime.
                self.presented = self.presented.retained();
            }
            self.has_frame |= skip_render_update(&self.render)?;
            return Ok(());
        }
        let handoff = match self.draw_photos(layout, pending, srgb, reset)? {
            photo::Draw::Native => return Ok(()),
            photo::Draw::Video => None,
            photo::Draw::Handoff(request) => Some(request),
        };
        let geometry_changed = !self.presented.matches(&layout);
        let needs_attach = !self.visual_attached;
        let (ox, oy, size) = physical_rect(layout.rect, layout.scale, layout.client_size);
        let size_changed = size != self.size;
        let immediate_present = geometry_changed || size_changed || needs_attach;
        // Commit the retained fit before entering mpv or allocating a new
        // chain. A superseded resize may have transformed the old buffer,
        // even when the viewport has already returned to its original size.
        if (size_changed || matches!(self.presented, PresentedFrame::Retained(_)))
            && self.has_frame
            && self.visual_attached
            && let Some(video) = layout.video_size
            && let Some((scale, dx, dy)) = retained_frame_fit(self.size, size, video)
        {
            // SAFETY: This thread exclusively owns the visual tree. Clip the
            // transformed letterbox to the new viewport, including sidebars.
            unsafe {
                let transform = self.comp.CreateScaleTransform()?;
                transform.SetScaleX2(scale)?;
                transform.SetScaleY2(scale)?;
                let clip = self.comp.CreateRectangleClip()?;
                clip.SetLeft2(-dx / scale)?;
                clip.SetTop2(-dy / scale)?;
                clip.SetRight2((size.0 as f32 - dx) / scale)?;
                clip.SetBottom2((size.1 as f32 - dy) / scale)?;
                // Serialize only the visual edits and the asynchronous commit
                // with layout publication. Never wait on the GPU under this lock.
                let current = latest.lock().unwrap_or_else(PoisonError::into_inner);
                if layout.can_refit(self.presented, &current) {
                    let bounds: &IDCompositionClip = &clip;
                    self.visual.SetClip(bounds)?;
                    let affine: &IDCompositionTransform = &transform;
                    self.visual.SetTransform(affine)?;
                    self.visual.SetOffsetX2(ox + dx)?;
                    self.visual.SetOffsetY2(oy + dy)?;
                    self.comp.Commit()?;
                }
            }
        }
        // SAFETY: This is D3D11 and runs on the sole render worker.
        let update = unsafe { self.render.update() };
        let new_frame = update & RenderContext::UPDATE_FRAME != 0;
        use super::SwapAction;
        let action = SwapAction::for_update(
            new_frame,
            self.has_frame,
            immediate_present,
            handoff.is_some(),
        );
        match action {
            SwapAction::Idle => return Ok(()),
            SwapAction::Confirm => return self.confirm_photo_present(handoff, pending),
            SwapAction::Render | SwapAction::Clear => {}
        }
        // ResizeBuffers discards the displayed buffers before a replacement
        // is ready. Keep the old chain bound and publish the first new buffer
        // and its offsets in a single DComp commit. Steady playback reuses it.
        let replacement = if size_changed {
            // SAFETY: Only this render worker owns `self.swap`, `self.factory`, and `self._device`.
            unsafe {
                let desc = DXGI_SWAP_CHAIN_DESC1 {
                    Width: size.0,
                    Height: size.1,
                    ..self.swap.GetDesc1()?
                };
                Some(
                    self.factory
                        .CreateSwapChainForComposition(&self._device, &desc, None)?,
                )
            }
        } else {
            None
        };
        let swap = replacement.as_ref().unwrap_or(&self.swap);
        if action == SwapAction::Render {
            // SAFETY: `swap` is a live composition swap chain on `self._device`; `texture` is
            // dropped before `Present` and only this thread uses `self.render`.
            unsafe {
                let texture: ID3D11Texture2D = swap.GetBuffer(0)?;
                self.render.render_d3d11(texture.as_raw())?;
                drop(texture);
                self.has_frame = true;
                // A relayout follows GPUI's paint. Do not wait another
                // refresh interval before publishing the replacement.
                swap.Present(u32::from(!immediate_present), Default::default())
                    .ok()?;
            }
            self.render.report_swap();
        } else {
            // Keep an opaque black backing surface sized to the viewport before
            // the first video frame arrives so WS_EX_NOREDIRECTIONBITMAP never
            // punches through to the desktop wallpaper.
            // SAFETY: Only this render worker accesses `self._device`, `self._context`, and `swap`.
            unsafe { clear_swap_black(&self._device, &self._context, swap)? };
        }
        // Commit visual offset *after* presenting the resized buffer so DComp
        // does not briefly display a stale-sized frame at the new offset.
        if immediate_present {
            if replacement.is_some() {
                // Present enqueues the first buffer independently of DComp.
                // Do not expose it until the GPU has finished rendering it.
                wait_for_render(&self._device)?;
            }
            // A newer request already queued a wake. Never bind a replacement
            // rendered for obsolete geometry during a burst of resize events.
            let current = latest.lock().unwrap_or_else(PoisonError::into_inner);
            if layout.discard_if_superseded(&current, &mut self.presented) {
                return Ok(());
            }
            // SAFETY: Only this render worker mutates `self.visual` and `self.comp`; `swap`
            // remains alive until committed and replaced in `self.swap`.
            unsafe {
                // Restate the intended content on a retry too. An earlier
                // SetContent may have succeeded before a later operation failed.
                self.visual.SetTransform(None::<&IDCompositionTransform>)?;
                self.visual.SetClip(None::<&IDCompositionClip>)?;
                self.visual.SetContent(swap)?;
                self.visual.SetOffsetX2(ox)?;
                self.visual.SetOffsetY2(oy)?;
                self.attach_visual(false)?;
                self.comp.Commit()?;
            }
            drop(current);
            if let Some(new_swap) = replacement {
                // Commit accepted the replacement. Retire the old chain now,
                // without stalling the next resize on a desktop-wide flush.
                self.swap = new_swap;
                self.size = size;
            }
            self.presented = PresentedFrame::Exact(layout);
        }
        self.confirm_photo_present(handoff, pending)
    }

    fn confirm_photo_present(
        &self,
        handoff: Option<Arc<[super::PhotoPlane]>>,
        pending: &Mutex<photo::Requests>,
    ) -> Result<()> {
        if self.has_frame
            && let Some(request) = handoff
        {
            // The tree and its flip-model swapchain have separate queues.
            // DComp may have reattached the *previous* mpv buffer (or the
            // startup black buffer) before DXGI's replacement is visible.
            // SAFETY: Only this worker owns the DComp device. Wait outside
            // all locks, once per photo handoff, never during normal video.
            unsafe {
                self.comp.WaitForCommitCompletion()?;
                wait_for_render(&self._device)?;
                DwmFlush()?;
            }
            pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .presented(&request);
        }
        Ok(())
    }
}

fn client_pixel_size(hwnd: HWND) -> Option<(u32, u32)> {
    let mut rect = RECT::default();
    // SAFETY: `hwnd` is a live window handle and `&mut rect` is stack storage.
    if unsafe { GetClientRect(hwnd, &mut rect) }.is_ok()
        && rect.right > rect.left
        && rect.bottom > rect.top
    {
        Some((
            (rect.right - rect.left) as u32,
            (rect.bottom - rect.top) as u32,
        ))
    } else {
        None
    }
}

/// Map the previous letterboxed image into the next viewport without
/// stretching the picture. Both viewports use mpv's centered aspect fit.
fn retained_frame_fit(
    old: (u32, u32),
    new: (u32, u32),
    (vw, vh): (f32, f32),
) -> Option<(f32, f32, f32)> {
    if !vw.is_finite() || !vh.is_finite() || vw <= 0. || vh <= 0. {
        return None;
    }
    let fit = |(w, h): (u32, u32)| (w as f32 / vw).min(h as f32 / vh);
    let ratio = fit(new) / fit(old);
    (ratio.is_finite() && ratio > 0.).then_some((
        ratio,
        (new.0 as f32 - old.0 as f32 * ratio) * 0.5,
        (new.1 as f32 - old.1 as f32 * ratio) * 0.5,
    ))
}

fn physical_rect(
    rect: [f64; 4],
    scale: f64,
    client_size: Option<(u32, u32)>,
) -> (f32, f32, (u32, u32)) {
    // Epsilon absorbs f32->f64 logical-to-physical round-trip noise (e.g.
    // 2160 / 1.75 as f32 * 1.75 = 2160.00009155) without clipping real subpixels.
    const EPS: f64 = 1e-3;
    let ox = (rect[0] * scale + EPS)
        .floor()
        .clamp(-1_000_000., 1_000_000.);
    let oy = (rect[1] * scale + EPS)
        .floor()
        .clamp(-1_000_000., 1_000_000.);
    let mut right = ((rect[0] + rect[2]) * scale - EPS)
        .ceil()
        .clamp(ox + 1., ox + MAX_TEXTURE_DIM);
    let mut bottom = ((rect[1] + rect[3]) * scale - EPS)
        .ceil()
        .clamp(oy + 1., oy + MAX_TEXTURE_DIM);
    if let Some((cw, ch)) = client_size
        && cw > 0
        && ch > 0
    {
        let max_x = cw as f64;
        let max_y = ch as f64;
        if ox >= 0. && ox < max_x {
            right = right.min(max_x).max(ox + 1.);
        }
        if oy >= 0. && oy < max_y {
            bottom = bottom.min(max_y).max(oy + 1.);
        }
    }
    (
        ox as f32,
        oy as f32,
        ((right - ox) as u32, (bottom - oy) as u32),
    )
}

unsafe fn clear_swap_black(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    swap: &IDXGISwapChain1,
) -> Result<()> {
    // SAFETY: Caller guarantees exclusive render-worker access to `device`, `context`, and `swap`;
    // `texture` and `rtv` are dropped before `Present`.
    unsafe {
        {
            let texture: ID3D11Texture2D = swap.GetBuffer(0)?;
            let mut rtv: Option<ID3D11RenderTargetView> = None;
            device.CreateRenderTargetView(&texture, None, Some(&mut rtv))?;
            if let Some(rtv) = rtv {
                context.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0]);
            }
        }
        swap.Present(0, Default::default()).ok()?;
    }
    Ok(())
}

impl Drop for Renderer {
    fn drop(&mut self) {
        // SAFETY: Runs on the render worker owning `self.target` and `self.comp` to detach the
        // visual tree cleanly before releasing COM references.
        unsafe {
            let _ = self.target.SetRoot(None);
            let _ = self.comp.Commit();
        }
    }
}

#[derive(Default)]
struct DisplayProfile {
    // The empty string clears mpv's previous ICC. It is never evidence that
    // Windows assigned the standard sRGB profile to this display.
    queued: Option<String>,
    srgb: bool,
    unavailable: bool,
}

impl DisplayProfile {
    fn refresh(&mut self, monitor: isize, mpv: &RenderHandle) {
        self.update(monitor_profile(monitor), |path| {
            mpv.set_display_icc_profile(path).map_err(Into::into)
        });
    }

    fn update(&mut self, profile: Result<String>, mut queue: impl FnMut(&str) -> Result<()>) {
        let result = profile.and_then(|path| {
            anyhow::ensure!(!path.is_empty(), "missing display ICC profile");
            if self.queued.as_ref() != Some(&path) {
                queue(&path)?;
                self.queued = Some(path);
            }
            Ok(())
        });
        if let Err(error) = result {
            self.srgb = false;
            if !self.unavailable {
                log::warn!("display ICC unavailable, disabling native photos: {error:#}");
            }
            self.unavailable = true;
            if self.queued.as_deref() != Some("") {
                self.queued = queue("").ok().map(|()| String::new());
            }
        } else {
            self.unavailable = false;
            self.srgb = photo::supports_display(self.queued.as_deref());
        }
    }
}

fn monitor_profile(monitor: isize) -> Result<String> {
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::UI::ColorSystem::GetICMProfileW;
    use windows::core::{PCWSTR, PWSTR};
    // SAFETY: `GetMonitorInfoW` validates `monitor` and fills NUL-terminated `szDevice`; the
    // created display DC is released via `DeleteDC` before returning, and `profile` is sized to `length`.
    unsafe {
        let monitor = HMONITOR(monitor as *mut _);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        GetMonitorInfoW(monitor, &mut info.monitorInfo).ok()?;
        let dc = CreateDCW(
            PCWSTR::null(),
            PCWSTR(info.szDevice.as_ptr()),
            PCWSTR::null(),
            None,
        );
        anyhow::ensure!(!dc.0.is_null(), "creating monitor color context failed");
        let mut length = 0;
        let _ = GetICMProfileW(dc, &mut length, None);
        let mut profile = vec![0u16; length as usize];
        let found = length > 0
            && GetICMProfileW(dc, &mut length, Some(PWSTR(profile.as_mut_ptr()))).as_bool();
        let _ = DeleteDC(dc);
        anyhow::ensure!(found, "reading the display ICC profile failed");
        let end = profile
            .iter()
            .position(|c| *c == 0)
            .context("incomplete display ICC path")?;
        Ok(String::from_utf16(&profile[..end])?)
    }
}

#[cfg(test)]
mod tests {
    use super::PresentedFrame::{Empty, Exact};
    use super::{
        DisplayProfile, Layout, MONITOR_POLL_INTERVAL, WinVideoSurface, physical_rect,
        render_timeout,
    };
    use crate::video::{SwapAction, VideoSurfaceBackend};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};

    #[test]
    fn retained_video_edges_track_the_new_client_before_the_first_resized_frame() {
        let windowed = (1280, 800);
        let maximized = (1920, 1040);
        let video = (3840., 2160.);
        let (scale, left, top) = super::retained_frame_fit(windowed, maximized, video).unwrap();
        assert!((left - 35.556).abs() < 0.01 && (top + 40. * scale).abs() < 0.01);
        assert!((left + 1280. * scale - 1884.444).abs() < 0.01);
        let (back, x, y) = super::retained_frame_fit(maximized, windowed, video).unwrap();
        assert!((x + back * left).abs() < 0.01 && (y - 40.).abs() < 0.01);
        assert!((scale * back - 1.).abs() < 0.001);
        assert_eq!(
            super::retained_frame_fit(windowed, (640, 400), (1080., 1920.)),
            Some((0.5, 0., 0.))
        );
        assert!(super::retained_frame_fit(windowed, maximized, (0., f32::NAN)).is_none());
    }

    fn initial_layout() -> Layout {
        Layout {
            rect: [0., 0., 1280., 720.],
            scale: 1.,
            video_size: None,
            client_size: None,
            monitor_check: 0,
            #[cfg(any(debug_assertions, feature = "devtools"))]
            force_reset: false,
            stopped: false,
        }
    }

    #[test]
    fn native_resize_only_publishes_a_known_full_client_video_viewport() {
        let video = Layout {
            video_size: Some((3840., 2160.)),
            client_size: Some((1600, 900)),
            scale: 1.25,
            ..initial_layout()
        };
        let mut full = video;
        assert!(!full.resize_client((0, 0)));
        assert!(full.same_frame(&video));
        assert!(full.resize_client((1920, 1040)));
        assert_eq!(full.rect, [0., 0., 1536., 832.]);
        assert_eq!(full.client_size, Some((1920, 1040)));
        assert!(!full.resize_client((1920, 1040)));
        assert!(full.resize_client((1600, 900)));
        assert!(full.same_frame(&video));
        for mut other in [
            Layout {
                rect: [0., 32., 1280., 688.],
                ..video
            },
            Layout {
                rect: [0., 0., 980., 720.],
                ..video
            },
            Layout {
                video_size: None,
                ..video
            },
            Layout {
                client_size: None,
                ..video
            },
            Layout {
                stopped: true,
                ..video
            },
        ] {
            let old = other;
            assert!(!other.resize_client((1920, 1040)));
            assert!(old.same_frame(&other));
        }
    }

    #[test]
    fn retained_fit_requires_a_published_video_and_a_current_matching_layout() {
        let video = Layout {
            video_size: Some((1920., 1080.)),
            ..initial_layout()
        };
        let target = Layout {
            scale: 1.5,
            ..video
        };
        assert!(target.can_refit(Exact(video), &target));
        let minimized = Exact(video).retained();
        assert!(target.can_refit(minimized, &target));
        assert!(!minimized.matches(&video));
        assert!(!target.can_refit(Empty.retained(), &target));
        assert!(!target.can_refit(Empty, &target));
        assert!(!target.can_refit(Exact(initial_layout()), &target));
        assert!(!target.can_refit(Exact(video), &video));
        assert!(!target.can_refit(
            Exact(video),
            &Layout {
                stopped: true,
                ..target
            }
        ));
        let rotated = Layout {
            video_size: Some((1080., 1920.)),
            ..target
        };
        assert!(!rotated.can_refit(Exact(video), &rotated));
        assert!(!target.can_refit(Exact(video), &rotated));
    }

    #[test]
    fn superseded_resizes_keep_refitting_the_bound_video_until_a_new_frame_commits() {
        let a = Layout {
            video_size: Some((3840., 2160.)),
            ..initial_layout()
        };
        let b = Layout { scale: 1.5, ..a };
        let c = Layout { scale: 2., ..a };
        let mut committed = Exact(a);
        for (stale, latest) in [(b, c), (c, b), (b, a)] {
            assert!(stale.discard_if_superseded(&latest, &mut committed));
            assert!(latest.can_refit(committed, &latest));
            assert!(!committed.matches(&latest));
        }
    }

    #[test]
    fn discarded_resize_redraws_the_only_paused_frame_even_at_the_original_size() {
        let a = initial_layout();
        for b in [
            Layout {
                rect: [0., 0., 1920., 1080.],
                ..a
            },
            Layout { scale: 1.5, ..a },
            Layout {
                client_size: Some((900, 600)),
                ..a
            },
        ] {
            let mut committed = Exact(a);
            assert!(b.discard_if_superseded(&a, &mut committed));
            for handoff in [false, true] {
                assert_eq!(
                    SwapAction::for_update(false, true, !committed.matches(&a), handoff),
                    SwapAction::Render,
                );
            }
        }
        let mut committed = Exact(a);
        assert!(!a.discard_if_superseded(
            &Layout {
                monitor_check: 1,
                ..a
            },
            &mut committed
        ));
        assert!(committed.matches(&a));
        assert!(a.discard_if_superseded(&Layout { stopped: true, ..a }, &mut committed));
    }

    #[test]
    fn dpi_and_rect_are_published_together_and_hide_preserves_scale() {
        let (wake, rx) = mpsc::sync_channel(2);
        let mut surface = WinVideoSurface {
            layout: Arc::new(Mutex::new(initial_layout())),
            photos: Default::default(),
            wake,
            worker: None,
            host: None,
            last_monitor_check: Instant::now(),
        };
        let rect = [24., 18., 800., 480.];
        surface.sync_display(1.5);
        assert_eq!(surface.layout.lock().unwrap().scale, 1.);
        surface.set_frame(rect, Some(1.5), Some((1920., 1080.)));
        assert!(rx.try_recv().is_ok());
        let published = *surface.layout.lock().unwrap();
        assert_eq!((published.rect, published.scale), (rect, 1.5));
        assert!(published.monitor_check > 0);
        surface.set_frame([0.; 4], None, None);
        let hidden = *surface.layout.lock().unwrap();
        assert_eq!((hidden.rect, hidden.scale), ([0.; 4], 1.5));
        surface.set_frame(rect, Some(1.5), Some((1920., 1080.)));
        assert_eq!(surface.layout.lock().unwrap().rect, rect);
    }

    #[test]
    fn photo_poll_does_not_restart_on_each_render_wake_or_wake_idle_video() {
        let interval = MONITOR_POLL_INTERVAL;
        assert_eq!(render_timeout(false, false, interval), None);
        assert_eq!(render_timeout(false, true, Duration::ZERO), Some(interval));
        assert_eq!(
            render_timeout(false, true, interval / 2),
            Some(interval / 2)
        );
        assert_eq!(
            render_timeout(false, true, interval * 2),
            Some(Duration::ZERO)
        );
        assert_eq!(
            render_timeout(true, true, interval),
            Some(Duration::from_millis(100))
        );
    }

    #[test]
    fn icc_profile_update_deduplicates_identical_paths() {
        let mut profile = DisplayProfile::default();
        let mut queued = Vec::new();
        let mut queue = |path: &str| {
            queued.push(path.to_owned());
            Ok(())
        };
        for path in ["first.icm", "first.icm", "second.icm", "second.icm"] {
            profile.update(Ok(path.to_owned()), &mut queue);
        }
        assert_eq!(queued, ["first.icm", "second.icm"]);
        assert!(!profile.srgb);
    }

    #[test]
    fn photo_display_query_failure_clears_mpv_once_and_revokes_native_until_recovery() {
        let mut profile = DisplayProfile {
            queued: Some("first.icm".into()),
            srgb: true,
            unavailable: false,
        };
        let mut queued = Vec::new();
        let mut queue = |path: &str| {
            queued.push(path.to_owned());
            Ok(())
        };
        for failure in [Err(anyhow::anyhow!("missing monitor")), Ok(String::new())] {
            profile.update(failure, &mut queue);
            assert!(!profile.srgb && profile.unavailable);
        }
        profile.update(Ok("first.icm".to_owned()), &mut queue);
        assert!(!profile.unavailable);
        assert_eq!(queued, ["", "first.icm"]);
    }

    #[test]
    fn photo_display_submission_failure_retries_a_failed_clear() {
        let mut profile = DisplayProfile::default();
        profile.update(Ok("monitor.icm".into()), |_| {
            Err(anyhow::anyhow!("mpv unavailable"))
        });
        assert!(!profile.srgb && profile.queued.is_none());
        profile.update(Err(anyhow::anyhow!("unavailable")), |path| {
            assert!(path.is_empty());
            Ok(())
        });
        assert!(!profile.srgb && profile.queued.as_deref() == Some(""));
    }

    #[test]
    fn physical_rect_avoids_fractional_dpi_overflow_in_4k_fullscreen() {
        // Real 4K (3840x2160) at 175% DPI logical bounds from GPUI f32->f64 round-trip.
        let (ox, oy, size) = physical_rect(
            [0.0, 0.0, 2194.28564453125, 1234.2857666015625],
            1.75,
            Some((3840, 2160)),
        );
        assert_eq!(ox, 0.0);
        assert_eq!(oy, 0.0);
        assert_eq!(size, (3840, 2160));
    }

    #[test]
    fn physical_rect_clamps_to_client_bounds_and_preserves_subpixel_coverage() {
        let (ox, oy, size) = physical_rect([0.0, 38.0, 1000.0, 600.0], 1.75, Some((3840, 2160)));
        assert_eq!(ox, 0.0);
        assert_eq!(oy, 66.0);
        assert_eq!(size, (1750, 1051));

        let (_, _, clamped) = physical_rect([0.0, 0.0, 2500.0, 1500.0], 1.75, Some((3840, 2160)));
        assert_eq!(clamped, (3840, 2160));
    }

    #[test]
    fn physical_rect_stops_exactly_at_flow_docked_bar_top_across_fractional_dpis() {
        let round_half_toward_zero = |v: f32| (v.abs() - 0.5_f32).ceil().copysign(v);
        let round_to_dp = |logical: f32, scale: f32| round_half_toward_zero(logical * scale);

        let scales = [1.0_f32, 1.25, 1.5, 1.75, 2.0, 2.25, 2.5, 3.0];
        let dock_heights = [36.0_f32, 40.0, 44.0, 56.0, 58.0, 65.0, 72.0];
        let titlebars = [0.0_f32, 30.0, 32.0, 36.0, 40.0];
        let clients: &[(u32, u32)] = &[
            (1280, 720),
            (1920, 1080),
            (2560, 1440),
            (2800, 1575),
            (3840, 2160),
            (1366, 768),
        ];

        for &scale in &scales {
            for &(client_w, client_h) in clients {
                let logical_w = client_w as f32 / scale;
                for &titlebar_h in &titlebars {
                    let titlebar_dp = if titlebar_h > 0.0 {
                        round_to_dp(titlebar_h, scale)
                    } else {
                        0.0
                    };
                    for &dock_h in &dock_heights {
                        let dock_h_dp = round_to_dp(dock_h, scale);
                        let dock_top_dp = client_h as f32 - dock_h_dp;
                        let video_y = titlebar_dp / scale;
                        let video_h = (dock_top_dp - titlebar_dp) / scale;
                        let (ox, oy, size) = physical_rect(
                            [
                                0.0,
                                f64::from(video_y),
                                f64::from(logical_w),
                                f64::from(video_h),
                            ],
                            f64::from(scale),
                            Some((client_w, client_h)),
                        );
                        assert_eq!(ox, 0.0);
                        assert_eq!(
                            oy as u32, titlebar_dp as u32,
                            "video top drifted at scale={scale} client=({client_w},{client_h}) titlebar={titlebar_h} dock={dock_h}"
                        );
                        assert_eq!(
                            oy as u32 + size.1,
                            dock_top_dp as u32,
                            "video underlay bled or gapped at docked bar edge: scale={scale} client=({client_w},{client_h}) titlebar={titlebar_h} dock={dock_h}"
                        );
                        assert_eq!(size.0, client_w);
                    }
                }
            }
        }
    }

    #[test]
    fn native_resize_preserves_gpui_layout_when_flow_docked_bar_reserves_bottom_height() {
        // Even in fullscreen/frameless (`x == 0, y == 0`), a flow-docked bottom bar
        // reduces viewport height below client height so Win32 resize must not stretch
        // the video swapchain behind the docked bar.
        let mut flow_docked = Layout {
            rect: [0.0, 0.0, 1536.0, 864.0 - 58.0],
            scale: 1.25,
            video_size: Some((1920.0, 1080.0)),
            client_size: Some((1920, 1080)),
            ..initial_layout()
        };
        let snapshot = flow_docked;
        assert!(!flow_docked.resize_client((2560, 1440)));
        assert!(flow_docked.same_frame(&snapshot));
    }

    #[test]
    fn d3d11_device_creation_prefers_video_support_with_bgra_fallback() {
        let attempts = super::d3d11_device_flag_attempts();
        assert_eq!(
            attempts[0].0,
            super::D3D11_CREATE_DEVICE_BGRA_SUPPORT.0 | super::D3D11_CREATE_DEVICE_VIDEO_SUPPORT.0
        );
        assert_eq!(attempts[1], super::D3D11_CREATE_DEVICE_BGRA_SUPPORT);
    }
}
