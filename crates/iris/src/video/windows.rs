//! Independent D3D11 device, composed on a click-through underlay HWND synced
//! after the matching GPUI frame behind its transparent `WS_EX_NOREDIRECTIONBITMAP`
//! window.
//! Only the render worker touches its immediate context and mpv render API.

mod photo;

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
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
            D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
            ID3D11DeviceContext, ID3D11RenderTargetView, ID3D11Texture2D,
        },
        DirectComposition::{
            DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, DCOMPOSITION_BORDER_MODE_HARD,
            DCompositionCreateDevice, IDCompositionDevice, IDCompositionScaleTransform,
            IDCompositionTarget, IDCompositionTransform, IDCompositionVisual,
        },
        Dwm::DwmFlush,
        Dxgi::{
            Common::*, DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
            DXGI_ERROR_DRIVER_INTERNAL_ERROR, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
            DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
            IDXGIDevice, IDXGIFactory2, IDXGISwapChain1,
        },
    },
    System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
    UI::WindowsAndMessaging::{GetClientRect, IsIconic},
};
use windows::core::Interface;

const MONITOR_POLL_INTERVAL: Duration = Duration::from_millis(500);
const VID_CAPTURE_TIMEOUT: Duration = Duration::from_millis(150);
const MAX_TEXTURE_DIM: f64 = 16_384.;

// A still can outlive the last mpv or window event. Keep the existing
// minimized/error retry cadence, and let idle video continue to block.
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
    monitor_check: u64,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    force_reset: bool,
    stopped: bool,
}

pub(super) struct WinVideoSurface {
    layout: Arc<Mutex<Layout>>,
    photos: Arc<Mutex<photo::Requests>>,
    wake: mpsc::SyncSender<()>,
    worker: Option<JoinHandle<()>>,
    underlay: Option<crate::platform::WinVideoUnderlay>,
    scale: Cell<f64>,
    last_monitor_check: Instant,
}

impl VideoSurfaceBackend for WinVideoSurface {
    fn attach(
        window: &gpui::Window,
        mpv: RenderHandle,
        recovery: VideoRecoveryHandle,
    ) -> Result<(Self, UnboundedReceiver<VideoReset>)> {
        // GPUI 0.3.0 binds `CreateTargetForHwnd(top_hwnd, false)`, so Iris hosts its own
        // DComp target on an unowned click-through underlay HWND synced behind `top_hwnd`.
        let underlay = crate::platform::WinVideoUnderlay::create(window)
            .context("creating Windows video underlay")?;
        let top_hwnd_raw = underlay.top_hwnd();
        let video_hwnd_raw = underlay.video_hwnd();
        // SDR output; use the monitor's ICC when one is installed. HDR/EDR is
        // intentionally not inferred from a 10-bit source or an HDR desktop.
        mpv.set_display_color_target("bt.709", "srgb")?;
        let initial_monitor = monitor_of(HWND(top_hwnd_raw as *mut _));
        let mut profile = DisplayProfile::default();
        profile.refresh(initial_monitor, &mpv);
        let render_mpv = mpv.clone();
        let raw_scale = window.scale_factor() as f64;
        let scale = if raw_scale.is_finite() && raw_scale > 0. {
            raw_scale
        } else {
            1.
        };
        let layout = Arc::new(Mutex::new(Layout {
            rect: [0., 0., 1., 1.],
            scale,
            monitor_check: 0,
            #[cfg(any(debug_assertions, feature = "devtools"))]
            force_reset: false,
            stopped: false,
        }));
        let (wake, rx) = mpsc::sync_channel(1);
        let underlay_cover = underlay.underlay_cover();
        crate::platform::register_video_underlay_wake(top_hwnd_raw, wake.clone());
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let (reset_tx, reset_rx) = unbounded();
        let shared = layout.clone();
        let photos = Arc::new(Mutex::new(photo::Requests::default()));
        let pending = photos.clone();
        let callback_wake = wake.clone();
        let worker =
            iris_base::rt::spawn_thread(iris_base::rt::ThreadRole::VideoSurface, move || {
                // COM and every D3D/render resource remain on this thread.
                let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
                let top_hwnd = HWND(top_hwnd_raw as *mut _);
                let video_hwnd = HWND(video_hwnd_raw as *mut _);
                let renderer = unsafe {
                    Renderer::new(
                        top_hwnd,
                        video_hwnd,
                        underlay_cover.clone(),
                        render_mpv.clone(),
                        callback_wake.clone(),
                    )
                };
                match renderer {
                    Ok(initial_renderer) => {
                        let _ = ready_tx.send(Ok(()));
                        let mut renderer = initial_renderer;
                        let mut current_monitor = initial_monitor;
                        let mut checked = Instant::now();
                        let mut last_check_gen = 0u64;
                        let mut retry_frame = false;
                        let mut minimized = false;
                        let mut logged_frame_error = false;
                        let mut consecutive_frame_errors = 0u32;
                        loop {
                            let photo_visible = renderer.photos.is_some();
                            if let Some(timeout) = render_timeout(
                                retry_frame || minimized,
                                photo_visible,
                                checked.elapsed(),
                            ) {
                                match rx.recv_timeout(timeout) {
                                    Ok(()) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                                }
                            } else if rx.recv().is_err() {
                                break;
                            }
                            let layout = {
                                #[cfg(any(debug_assertions, feature = "devtools"))]
                                {
                                    let mut g =
                                        shared.lock().unwrap_or_else(PoisonError::into_inner);
                                    let s = *g;
                                    g.force_reset = false;
                                    s
                                }
                                #[cfg(not(any(debug_assertions, feature = "devtools")))]
                                {
                                    *shared.lock().unwrap_or_else(PoisonError::into_inner)
                                }
                            };
                            if layout.stopped {
                                break;
                            }
                            // Check minimized state on GPUI's top-level HWND, never the popup underlay.
                            minimized = unsafe { IsIconic(top_hwnd).as_bool() };
                            let handoff_generation =
                                crate::platform::underlay_handoff_generation(top_hwnd);
                            let due = checked.elapsed() >= MONITOR_POLL_INTERVAL;
                            if layout.monitor_check != last_check_gen || (due && photo_visible) {
                                last_check_gen = layout.monitor_check;
                                let monitor = monitor_of(top_hwnd);
                                if due || monitor != current_monitor {
                                    current_monitor = monitor;
                                    profile.refresh(monitor, &render_mpv);
                                    checked = Instant::now();
                                }
                            }
                            let srgb = profile.srgb;
                            let draw_res = {
                                #[cfg(any(debug_assertions, feature = "devtools"))]
                                if layout.force_reset {
                                    Err(windows::core::Error::from(DXGI_ERROR_DEVICE_REMOVED)
                                        .into())
                                } else {
                                    unsafe {
                                        renderer.draw(layout, minimized, &pending, srgb, &reset_tx)
                                    }
                                }
                                #[cfg(not(any(debug_assertions, feature = "devtools")))]
                                unsafe {
                                    renderer.draw(layout, minimized, &pending, srgb, &reset_tx)
                                }
                            };
                            match draw_res {
                                Ok(()) => {
                                    // A covered handoff is revealed only after
                                    // this worker has completed the resize,
                                    // present, and DComp commit for the new
                                    // layout. The generation check drops a
                                    // frame that raced a newer layout request.
                                    let valid_handoff_layout = !minimized
                                        && layout.rect.iter().all(|value| value.is_finite())
                                        && layout.scale.is_finite()
                                        && layout.scale > 0.
                                        && layout.rect[2] > 0.
                                        && layout.rect[3] > 0.;
                                    if valid_handoff_layout
                                        && let Some(generation) = handoff_generation
                                    {
                                        if crate::platform::underlay_handoff_generation(top_hwnd)
                                            == Some(generation)
                                        {
                                            crate::platform::signal_video_underlay_ready(
                                                top_hwnd, generation,
                                            );
                                        }
                                    }
                                    retry_frame = false;
                                    logged_frame_error = false;
                                    consecutive_frame_errors = 0;
                                }
                                Err(e)
                                    if is_device_lost(&e, &renderer._device)
                                        || consecutive_frame_errors >= 2 =>
                                {
                                    let lost = is_device_lost(&e, &renderer._device);
                                    let err_str = format!("{e:#}");
                                    let count_str = consecutive_frame_errors.to_string();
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
                                        &recovery,
                                        &callback_wake,
                                        &shared,
                                        &rx,
                                    );
                                    drop(renderer);
                                    let Some(rebuilt) = rebuild_renderer(
                                        top_hwnd,
                                        video_hwnd,
                                        underlay_cover.clone(),
                                        &render_mpv,
                                        &callback_wake,
                                        &shared,
                                        &rx,
                                    ) else {
                                        break;
                                    };
                                    current_monitor = monitor_of(top_hwnd);
                                    profile.queued = None;
                                    profile.refresh(current_monitor, &render_mpv);
                                    checked = Instant::now();
                                    let restored_vid = match saved_vid {
                                        Some(track) => match recovery.restore_vid(track) {
                                            Ok(restored) => restored,
                                            Err(e) => {
                                                log::warn!("queuing video track recovery: {e}");
                                                false
                                            }
                                        },
                                        None => false,
                                    };
                                    logging::event_kv(
                                        EventLevel::Info,
                                        "video",
                                        "surface_rebuilt",
                                        &[("backend", "d3d11")],
                                    );
                                    let _ = reset_tx.unbounded_send(VideoReset {
                                        restored_vid,
                                        photo_failed: false,
                                    });
                                    renderer = rebuilt;
                                    retry_frame = false;
                                    logged_frame_error = false;
                                    consecutive_frame_errors = 0;
                                    let _ = callback_wake.try_send(());
                                }
                                Err(e) => {
                                    if !logged_frame_error {
                                        let err_str = format!("{e:#}");
                                        logging::event_kv(
                                            EventLevel::Warn,
                                            "video",
                                            "frame_error",
                                            &[("backend", "d3d11"), ("error", &err_str)],
                                        );
                                        logged_frame_error = true;
                                    }
                                    consecutive_frame_errors =
                                        consecutive_frame_errors.saturating_add(1);
                                    renderer.layout = None;
                                    retry_frame = true;
                                }
                            }
                        }
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                    }
                }
                if initialized {
                    unsafe { CoUninitialize() };
                }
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
                    underlay: Some(underlay),
                    scale: Cell::new(scale),
                    last_monitor_check: Instant::now(),
                },
                reset_rx,
            )),
            Err(e) => {
                let _ = worker.join();
                crate::platform::unregister_video_underlay_wake(top_hwnd_raw);
                drop(underlay);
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
            self.update_display(None);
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

    fn set_frame(&self, x: f64, y: f64, w: f64, h: f64) {
        self.set_frame_deferred(x, y, w, h);
        self.request_redraw();
    }

    fn set_frame_deferred(&self, x: f64, y: f64, w: f64, h: f64) {
        let mut layout = self.layout.lock().unwrap_or_else(PoisonError::into_inner);
        let rect = [x, y, w, h];
        if layout.rect == rect {
            return;
        }
        layout.rect = rect;
    }

    fn set_scale(&mut self, scale: f64) {
        let scale_valid = scale.is_finite() && scale > 0.;
        let scale_changed = scale_valid && self.scale.replace(scale) != scale;
        if self.update_display(scale_changed.then_some(scale)) {
            self.request_redraw();
        }
    }
}

impl WinVideoSurface {
    fn update_display(&mut self, scale: Option<f64>) -> bool {
        if scale.is_none() && self.last_monitor_check.elapsed() < MONITOR_POLL_INTERVAL {
            return false;
        }
        self.last_monitor_check = Instant::now();
        let mut layout = self.layout.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(scale) = scale {
            layout.scale = scale;
        }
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
        if let Some(underlay) = self.underlay.as_ref() {
            crate::platform::unregister_video_underlay_wake(underlay.top_hwnd());
        }
        // Release the underlay HWND strictly AFTER the worker exits and drops its DComp target.
        self.underlay.take();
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
/// drawing the first replacement buffer. Drain only this device's rendering
/// before the desktop flush, once per mpv photo load.
fn wait_for_photo_render(device: &ID3D11Device) -> Result<()> {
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
            WAIT_TIMEOUT => anyhow::bail!("photo GPU work timed out"),
            _ => return Err(std::io::Error::last_os_error().into()),
        }
    }
    Ok(())
}

fn rebuild_renderer(
    top_hwnd: HWND,
    video_hwnd: HWND,
    underlay_cover: Arc<AtomicBool>,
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
        match unsafe {
            Renderer::new(
                top_hwnd,
                video_hwnd,
                underlay_cover.clone(),
                mpv.clone(),
                wake.clone(),
            )
        } {
            Ok(renderer) => return Some(renderer),
            Err(e) => log::warn!("recreating D3D11 surface failed: {e:#}"),
        }
        delay = (delay * 2).min(Duration::from_secs(2));
    }
}

fn is_device_lost(err: &anyhow::Error, device: &ID3D11Device) -> bool {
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
    unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) }.0 as isize
}

struct Renderer {
    // Top-level GPUI HWND used for client pixel size queries; the DComp target binds to `video_hwnd`.
    hwnd: HWND,
    render: RenderContext,
    swap: IDXGISwapChain1,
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
    underlay_cover: Arc<AtomicBool>,
    layout: Option<Layout>,
    photos: Option<photo::Scene>,
    size: (u32, u32),
    has_frame: bool,
    visual_attached: bool,
}

impl Renderer {
    unsafe fn new(
        top_hwnd: HWND,
        video_hwnd: HWND,
        underlay_cover: Arc<AtomicBool>,
        mpv: RenderHandle,
        wake: mpsc::SyncSender<()>,
    ) -> Result<Self> {
        let (mut device, mut context) = (None, None);
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }
        let device = device.context("D3D11 device missing")?;
        let context = context.context("D3D11 context missing")?;
        let dxgi: IDXGIDevice = device.cast()?;
        let adapter = unsafe { dxgi.GetAdapter()? };
        let factory: IDXGIFactory2 = unsafe { adapter.GetParent()? };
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
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            ..Default::default()
        };
        let swap = unsafe { factory.CreateSwapChainForComposition(&device, &desc, None)? };
        unsafe { clear_swap_black(&device, &context, &swap)? };
        // Full-client opaque black backdrop below `visual` so `WS_EX_NOREDIRECTIONBITMAP`
        // never reveals the desktop through subpixel seams or while resizing `swap`.
        let backdrop_desc = DXGI_SWAP_CHAIN_DESC1 {
            BufferCount: 2,
            ..desc
        };
        let backdrop_swap =
            unsafe { factory.CreateSwapChainForComposition(&device, &backdrop_desc, None)? };
        unsafe { clear_swap_black(&device, &context, &backdrop_swap)? };
        let comp: IDCompositionDevice = unsafe { DCompositionCreateDevice(&dxgi)? };
        let target = unsafe { comp.CreateTargetForHwnd(video_hwnd, false)? };
        let root_visual = unsafe { comp.CreateVisual()? };
        let backdrop_visual = unsafe { comp.CreateVisual()? };
        let backdrop_scale = unsafe { comp.CreateScaleTransform()? };
        let visual = unsafe { comp.CreateVisual()? };
        unsafe {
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
        }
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
            hwnd: top_hwnd,
            render,
            swap,
            comp,
            target,
            _root_visual: root_visual,
            _backdrop_visual: backdrop_visual,
            _backdrop_scale: backdrop_scale,
            _backdrop_swap: backdrop_swap,
            visual,
            _device: device,
            _context: context,
            underlay_cover,
            layout: None,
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
    ) -> Result<()> {
        let handoff_pending = self.underlay_cover.load(Ordering::Acquire)
            && !crate::platform::handoff_frame_ready(self.hwnd);
        if self.underlay_cover.load(Ordering::Acquire) && !handoff_pending {
            // The frame has already been rendered and queued for reveal. Avoid
            // detaching it again while the UI thread consumes the ready post.
            return Ok(());
        }
        if handoff_pending {
            // Keep the popup and its opaque backdrop visible while replacing
            // the visual. Hiding this independent HWND would expose the
            // transparent GPUI host and the desktop for a compositor tick.
            unsafe { self.detach_visual()? };
        }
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
            }
            // Keep the latest image in mpv's current frame and redraw it with
            // the restored geometry even if no new frame arrives.
            self.layout = None;
            self.has_frame |= skip_render_update(&self.render)?;
            return Ok(());
        }
        let handoff = match self.draw_photos(layout, pending, srgb, reset)? {
            photo::Draw::Native => return Ok(()),
            photo::Draw::Video => None,
            photo::Draw::Handoff(request) => Some(request),
        };
        let geometry_changed = self
            .layout
            .is_none_or(|prev| prev.rect != layout.rect || prev.scale != layout.scale);
        let needs_attach = !self.visual_attached;
        // SAFETY: This is D3D11 and runs on the sole render worker.
        let update = unsafe { self.render.update() };
        let new_frame = update & RenderContext::UPDATE_FRAME != 0;
        let (ox, oy, size) = physical_rect(layout.rect, layout.scale, client_pixel_size(self.hwnd));
        let size_changed = size != self.size;
        let immediate_present = geometry_changed || size_changed || needs_attach || handoff_pending;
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
        if size_changed {
            unsafe {
                // Ensure no swapchain render target remains bound before resizing.
                self._context.OMSetRenderTargets(None, None);
                self._context.Flush();
                self.swap.ResizeBuffers(
                    0,
                    size.0,
                    size.1,
                    DXGI_FORMAT_UNKNOWN,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )?;
            }
            self.size = size;
        }
        if action == SwapAction::Render {
            let texture: ID3D11Texture2D = unsafe { self.swap.GetBuffer(0)? };
            unsafe {
                self.render.render_d3d11(texture.as_raw())?;
            }
            drop(texture);
            self.has_frame = true;
            unsafe {
                // Avoid stalling geometry/resize commits on VSync so the video
                // swapchain tracks GPUI's immediate `WM_SIZE` repaints tightly.
                self.swap
                    .Present(u32::from(!immediate_present), Default::default())
                    .ok()?;
                if immediate_present {
                    // A continuously playing flip-model swapchain can have
                    // queued presents after the first few minutes of playback.
                    // Drain the DWM queue before committing the new visual
                    // offset, otherwise the shell can reach its new bounds
                    // while the underlay still presents an older frame.
                    let _ = DwmFlush();
                }
            }
            self.render.report_swap();
        } else {
            // Keep an opaque black backing surface sized to the viewport before
            // the first video frame arrives so WS_EX_NOREDIRECTIONBITMAP never
            // punches through to the desktop wallpaper.
            unsafe { clear_swap_black(&self._device, &self._context, &self.swap)? };
        }
        // Commit visual offset *after* presenting the resized buffer so DComp
        // does not briefly display a stale-sized frame at the new offset.
        if immediate_present {
            unsafe {
                self.visual.SetOffsetX2(ox)?;
                self.visual.SetOffsetY2(oy)?;
                self.attach_visual(false)?;
                self.comp.Commit()?;
            }
            self.layout = Some(layout);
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
                wait_for_photo_render(&self._device)?;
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
    use super::{DisplayProfile, MONITOR_POLL_INTERVAL, physical_rect, render_timeout};
    use std::time::Duration;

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
}
