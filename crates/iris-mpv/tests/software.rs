//! Exercise the libmpv output actually used for the desktop software fallback.
//! The synthetic Y4M has two known colors, no audio and no external assets.
use std::{
    fs,
    io::Write,
    path::PathBuf,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use iris_mpv::render::SoftwareRenderer;
use iris_mpv::{EndReason, Event, Mpv, RenderHandle, Result};

fn player() -> Result<Arc<Mpv>> {
    let mut mpv = Mpv::create()?;
    for (k, v) in [
        ("config", "no"),
        ("access-references", "no"),
        ("vo", "libmpv"),
        ("ao", "null"),
        ("audio-file-auto", "no"),
        ("sub-auto", "no"),
        ("resume-playback", "no"),
        ("save-position-on-quit", "no"),
        ("aid", "no"),
        ("sid", "no"),
        ("hwdec", "no"),
        ("idle", "yes"),
        ("keep-open", "yes"),
        ("pause", "yes"),
    ] {
        mpv.set_option(k, v)?;
    }
    mpv.initialize()?;
    Ok(Arc::new(mpv))
}

fn subscribe(renderer: &mut SoftwareRenderer) -> mpsc::Receiver<()> {
    let (signal, updates) = mpsc::sync_channel(1);
    renderer.set_update_callback(move || {
        let _ = signal.try_send(());
    });
    updates
}

fn is_red([b, g, r, a]: [u8; 4]) -> bool {
    r > 200 && g < 50 && b < 50 && a == 255
}

fn is_blue([b, g, r, a]: [u8; 4]) -> bool {
    b > 200 && g < 50 && r < 50 && a == 255
}

fn drain_no_error(mpv: &Mpv) {
    while let Some(ev) = mpv.wait_event(0.0) {
        assert!(!matches!(
            ev,
            Event::EndFile {
                reason: EndReason::Error,
                ..
            }
        ));
    }
}

struct Clip(PathBuf);

impl Clip {
    fn new() -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "iris-mpv-{}-{}.y4m",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = fs::File::create_new(&path).unwrap();
        file.write_all(b"YUV4MPEG2 W64 H32 F10:1 Ip A1:1 C420jpeg\n")
            .unwrap();
        let (red, blue) = ([81, 90, 240], [41, 240, 110]);
        for (top, bottom) in [(red, blue), (blue, red)] {
            for _ in 0..5 {
                file.write_all(b"FRAME\n").unwrap();
                for (plane, count) in [64 * 16, 32 * 8, 32 * 8].into_iter().enumerate() {
                    file.write_all(&vec![top[plane]; count]).unwrap();
                    file.write_all(&vec![bottom[plane]; count]).unwrap();
                }
            }
        }
        Self(path)
    }
}

impl Drop for Clip {
    fn drop(&mut self) {
        let removed = fs::remove_file(&self.0);
        if !std::thread::panicking() {
            removed.expect("the synthetic clip should be released");
        }
    }
}

#[test]
fn renders_real_updates_as_tight_opaque_bgra() -> Result<()> {
    let (clip, mpv) = (Clip::new(), player()?);
    let mut renderer = SoftwareRenderer::new(RenderHandle::new(Arc::clone(&mpv)))?;
    for (w, h) in [
        (0, 1),
        (1, 0),
        (4097, 1),
        (1, 4097),
        (1920, 1081),
        (u32::MAX, u32::MAX),
    ] {
        assert!(matches!(renderer.render(w, h), Err(err) if err.code == -4));
    }
    let updates = subscribe(&mut renderer);
    mpv.command_async(&["loadfile", clip.0.to_str().unwrap(), "replace"])?;
    let (deadline, mut seen_red) = (Instant::now() + Duration::from_secs(5), false);
    while Instant::now() < deadline {
        drain_no_error(&mpv);
        if updates.recv_timeout(Duration::from_millis(30)).is_err() || !renderer.update() {
            continue;
        }
        let frame = renderer.render(65, 32)?;
        renderer.report_swap();
        assert_eq!(frame.len(), 65 * 32 * 4);
        let pixels = frame.as_chunks::<4>().0;
        assert!(pixels.iter().all(|p| p[3] == 255));
        let (top, bottom) = (pixels[8 * 65 + 32], pixels[24 * 65 + 32]);
        if !seen_red && is_red(top) && is_blue(bottom) {
            seen_red = true;
            mpv.set_property_string_async("pause", "no")?;
        } else if seen_red && is_blue(top) && is_red(bottom) {
            return Ok(());
        }
    }
    panic!("expected red followed by blue before timeout (red={seen_red})");
}

#[test]
fn replacing_and_dropping_renderer_detaches_callbacks_and_releases_player() -> Result<()> {
    let mpv = player()?;
    let weak = Arc::downgrade(&mpv);
    let mut renderer = SoftwareRenderer::new(RenderHandle::new(mpv))?;
    let first = subscribe(&mut renderer);
    first.recv_timeout(Duration::from_secs(1)).unwrap();
    let second = subscribe(&mut renderer);
    second.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(first.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    assert!(weak.upgrade().is_some());
    drop(renderer);
    assert_eq!(second.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    assert!(weak.upgrade().is_none());
    Ok(())
}

#[test]
fn hidden_surface_skips_then_cancels_with_an_outstanding_frame() -> Result<()> {
    let mpv = player()?;
    let mut renderer = SoftwareRenderer::new(RenderHandle::new(Arc::clone(&mpv)))?;
    let updates = subscribe(&mut renderer);
    let clip = format!(
        "memory://YUV4MPEG2 W16 H16 F10:1 Ip A1:1 C420jpeg\n{}",
        format!("FRAME\n{}", "x".repeat(384)).repeat(20)
    );
    mpv.set_property_string_async("pause", "no")?;
    mpv.command_async(&["loadfile", &clip, "replace"])?;
    let (deadline, mut loaded, mut skipped) =
        (Instant::now() + Duration::from_secs(5), false, false);
    while Instant::now() < deadline {
        while let Some(event) = mpv.wait_event(0.0) {
            loaded |= matches!(event, Event::FileLoaded);
        }
        if updates.recv_timeout(Duration::from_millis(30)).is_err() || !renderer.update() {
            continue;
        }
        if skipped {
            drop(renderer);
            while updates.try_recv().is_ok() {}
            assert_eq!(updates.try_recv(), Err(mpsc::TryRecvError::Disconnected));
            assert_eq!(Arc::strong_count(&mpv), 1);
            mpv.command(&["stop"])?;
            return Ok(());
        }
        renderer.skip_frame()?;
        renderer.report_swap();
        skipped = loaded;
    }
    panic!("no pending frame after hiding the surface (loaded={loaded}, skipped={skipped})");
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use iris_mpv::render::{MacRenderer, SurfaceFrame};
    use std::{ffi::c_void, ptr};

    #[link(name = "IOSurface", kind = "framework")]
    unsafe extern "C" {
        fn IOSurfaceLock(surface: *mut c_void, flags: u32, seed: *mut u32) -> i32;
        fn IOSurfaceUnlock(surface: *mut c_void, flags: u32, seed: *mut u32) -> i32;
        fn IOSurfaceGetBaseAddress(surface: *mut c_void) -> *const u8;
        fn IOSurfaceGetBytesPerRow(surface: *mut c_void) -> usize;
        fn IOSurfaceGetWidth(surface: *mut c_void) -> usize;
        fn IOSurfaceGetHeight(surface: *mut c_void) -> usize;
        fn IOSurfaceIncrementUseCount(surface: *mut c_void);
        fn IOSurfaceDecrementUseCount(surface: *mut c_void);
    }

    fn colors(frame: &SurfaceFrame) -> [[u8; 4]; 2] {
        let ptr = frame.as_ptr();
        // SAFETY: The lease keeps the 65×32 BGRA surface alive and excludes reuse while locked.
        unsafe {
            assert_eq!((IOSurfaceGetWidth(ptr), IOSurfaceGetHeight(ptr)), (65, 32));
            let stride = IOSurfaceGetBytesPerRow(ptr);
            assert!(stride >= 65 * 4 && IOSurfaceLock(ptr, 1, ptr::null_mut()) == 0);
            let base = IOSurfaceGetBaseAddress(ptr);
            assert!(!base.is_null());
            let samples = [8, 24].map(|y| base.add(y * stride + 32 * 4).cast::<[u8; 4]>().read());
            assert_eq!(IOSurfaceUnlock(ptr, 1, ptr::null_mut()), 0);
            samples
        }
    }

    #[test]
    fn mac_surface_or_software_if_acceleration_unavailable() -> Result<()> {
        let mpv = player()?;
        let weak = Arc::downgrade(&mpv);
        let handle = RenderHandle::new(Arc::clone(&mpv));
        let mut renderer = match MacRenderer::new(handle.clone()) {
            Ok(r) => r,
            Err(_) if std::env::var_os("IRIS_TEST_REQUIRE_SURFACE").is_none() => {
                let mut sw = SoftwareRenderer::new(handle)?;
                assert_eq!(sw.render(65, 32)?.len(), 65 * 32 * 4);
                return Ok(());
            }
            Err(err) => return Err(err),
        };
        drop(handle);
        for (w, h) in [(0, 32), (4097, 1), (3840, 2161)] {
            assert!(renderer.render(w, h).is_err());
        }
        let (signal, updates) = mpsc::sync_channel(1);
        renderer.set_update_callback(move || {
            let _ = signal.try_send(());
        });
        let clip = Clip::new();
        mpv.command_async(&["loadfile", clip.0.to_str().unwrap(), "replace"])?;
        let (mut saved, deadline, mut drew) = (None, Instant::now() + Duration::from_secs(7), 0);
        while Instant::now() < deadline {
            drain_no_error(&mpv);
            if updates.recv_timeout(Duration::from_millis(30)).is_err() || !renderer.update() {
                continue;
            }
            let frame = renderer.render(65, 32)?.expect("free slot");
            drew += 1;
            let [top, bottom] = colors(&frame);
            if saved.is_none() && is_red(top) && is_blue(bottom) {
                saved = Some(frame);
                mpv.set_property_string_async("pause", "no")?;
            } else if saved.is_some() && is_blue(top) && is_red(bottom) {
                let pending = renderer.render(65, 32)?.expect("third surface");
                let last = renderer.render(65, 32)?.expect("fourth surface");
                assert!(renderer.render(65, 32)?.is_none());
                let in_use = pending.as_ptr();
                // SAFETY: Models a compositor lease outside our own process.
                unsafe { IOSurfaceIncrementUseCount(in_use) };
                drop(pending);
                assert!(renderer.render(65, 32)?.is_none());
                unsafe { IOSurfaceDecrementUseCount(in_use) };
                let reused = renderer.render(65, 32)?.expect("released slot");
                assert_eq!(reused.as_ptr(), in_use);
                drop(reused);
                let resized = renderer.render(320, 180)?.expect("reallocated slot");
                // SAFETY: The resized lease keeps this IOSurface alive.
                unsafe {
                    assert_eq!(
                        (
                            IOSurfaceGetWidth(resized.as_ptr()),
                            IOSurfaceGetHeight(resized.as_ptr())
                        ),
                        (320, 180)
                    );
                }
                assert!(renderer.render(320, 180)?.is_none());
                drop((last, resized, frame, renderer, mpv));
                assert!(weak.upgrade().is_none());
                let [top, bottom] = colors(saved.as_ref().unwrap());
                assert!(is_red(top) && is_blue(bottom), "draws={drew}");
                return Ok(());
            }
        }
        panic!(
            "missing native red/blue frames (first={}, draws={drew})",
            saved.is_some()
        );
    }
}
