//! Exercise the libmpv output actually used for the desktop software fallback.
//! The synthetic Y4M has two known colors, no audio and no external assets.
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use iris_mpv::render::SoftwareRenderer;
use iris_mpv::{EndReason, Event, Mpv, RenderHandle, Result};

fn player() -> Result<Arc<Mpv>> {
    let mut mpv = Mpv::create()?;
    for (name, value) in [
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
        mpv.set_option(name, value)?;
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
        let clip = Self(path);
        file.write_all(b"YUV4MPEG2 W64 H32 F10:1 Ip A1:1 C420jpeg\n")
            .unwrap();
        // BT.601 studio-range red above blue. Swap the halves after 0.5s.
        let red = [81, 90, 240];
        let blue = [41, 240, 110];
        for (top, bottom) in [(red, blue), (blue, red)] {
            for _ in 0..5 {
                file.write_all(b"FRAME\n").unwrap();
                for (plane, count) in [64 * 16, 32 * 8, 32 * 8].into_iter().enumerate() {
                    file.write_all(&vec![top[plane]; count]).unwrap();
                    file.write_all(&vec![bottom[plane]; count]).unwrap();
                }
            }
        }
        clip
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
    let clip = Clip::new();
    let mpv = player()?;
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
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut seen_red = false;
    while Instant::now() < deadline {
        while let Some(event) = mpv.wait_event(0.0) {
            if let Event::EndFile {
                reason: EndReason::Error,
                error,
                ..
            } = event
            {
                panic!("synthetic input failed to open ({error})");
            }
        }
        if updates.recv_timeout(Duration::from_millis(30)).is_err() || !renderer.update() {
            continue;
        }
        // A non-aligned row length catches accidental padding leaking into the next row.
        let frame = renderer.render(65, 32)?;
        renderer.report_swap();
        assert_eq!(frame.len(), 65 * 32 * 4);
        let pixels = frame.as_chunks::<4>().0;
        assert!(pixels.iter().all(|p| p[3] == 255));
        let top = pixels[8 * 65 + 32];
        let bottom = pixels[24 * 65 + 32];
        let red = |[b, g, r, _]: [u8; 4]| r > 200 && g < 50 && b < 50;
        let blue = |[b, g, r, _]: [u8; 4]| b > 200 && g < 50 && r < 50;
        if !seen_red && red(top) && blue(bottom) {
            seen_red = true;
            mpv.set_property_string_async("pause", "no")?;
        } else if seen_red && blue(top) && red(bottom) {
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
    let first_events = subscribe(&mut renderer);
    first_events.recv_timeout(Duration::from_secs(1)).unwrap();
    let second_events = subscribe(&mut renderer);
    second_events.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(
        first_events.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    );
    assert!(weak.upgrade().is_some());
    drop(renderer);
    assert_eq!(
        second_events.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    );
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
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut loaded = false;
    let mut skipped = false;
    while Instant::now() < deadline {
        while let Some(event) = mpv.wait_event(0.0) {
            loaded |= matches!(event, Event::FileLoaded);
        }
        if updates.recv_timeout(Duration::from_millis(30)).is_err() || !renderer.update() {
            continue;
        }
        if skipped {
            // Simulate the surface closing before the next frame can be delivered.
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
    use std::ffi::c_void;
    use std::ptr;

    // CPU readback is for this test only. The program uses the surface directly.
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
        // SAFETY: The lease keeps the 65×32 BGRA surface alive and excludes
        // reuse. Read the two pixels inside their actual row pitch while locked.
        unsafe {
            assert_eq!(IOSurfaceGetWidth(ptr), 65);
            assert_eq!(IOSurfaceGetHeight(ptr), 32);
            let stride = IOSurfaceGetBytesPerRow(ptr);
            assert!(stride >= 65 * 4);
            assert_eq!(IOSurfaceLock(ptr, 1, ptr::null_mut()), 0);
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
            Ok(renderer) => renderer,
            Err(err) if std::env::var_os("IRIS_TEST_REQUIRE_SURFACE").is_none() => {
                eprintln!("No accelerated surface ({err}), checking the software fallback");
                let mut software = SoftwareRenderer::new(handle)?;
                assert_eq!(software.render(65, 32)?.len(), 65 * 32 * 4);
                return Ok(());
            }
            Err(err) => return Err(err),
        };
        drop(handle);
        assert!(renderer.render(0, 32).is_err());
        assert!(renderer.render(4097, 1).is_err());
        assert!(renderer.render(3840, 2161).is_err());
        let (signal, updates) = mpsc::sync_channel(1);
        renderer.set_update_callback(move || {
            let _ = signal.try_send(());
        });
        let clip = Clip::new();
        mpv.command_async(&["loadfile", clip.0.to_str().unwrap(), "replace"])?;
        let mut saved = None;
        let deadline = Instant::now() + Duration::from_secs(7);
        let red = |[b, g, r, a]: [u8; 4]| r > 200 && g < 50 && b < 50 && a == 255;
        let blue = |[b, g, r, a]: [u8; 4]| b > 200 && g < 50 && r < 50 && a == 255;
        let mut drew = 0;
        while Instant::now() < deadline {
            while let Some(event) = mpv.wait_event(0.0) {
                assert!(!matches!(
                    event,
                    Event::EndFile {
                        reason: EndReason::Error,
                        ..
                    }
                ));
            }
            if updates.recv_timeout(Duration::from_millis(30)).is_err() || !renderer.update() {
                continue;
            }
            let frame = renderer.render(65, 32)?.expect("free slot");
            drew += 1;
            let [top, bottom] = colors(&frame);
            if saved.is_none() && red(top) && blue(bottom) {
                saved = Some(frame);
                mpv.set_property_string_async("pause", "no")?;
            } else if saved.is_some() && blue(top) && red(bottom) {
                // Two occupied slots. Retain two more without consuming them.
                let pending = renderer.render(65, 32)?.expect("third surface");
                let last = renderer.render(65, 32)?.expect("fourth surface");
                assert!(renderer.render(65, 32)?.is_none(), "must not grow the pool");
                let in_use = pending.as_ptr();
                // SAFETY: The pool retains this target throughout the two calls.
                // Model a lease held by a compositor outside our own process.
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
                    assert_eq!(IOSurfaceGetWidth(resized.as_ptr()), 320);
                    assert_eq!(IOSurfaceGetHeight(resized.as_ptr()), 180);
                }
                assert!(renderer.render(320, 180)?.is_none());
                drop((last, resized, frame));
                drop(renderer);
                drop(mpv);
                assert!(weak.upgrade().is_none());
                let [top, bottom] = colors(saved.as_ref().unwrap());
                assert!(
                    red(top) && blue(bottom),
                    "leased frame overwritten during playback"
                );
                eprintln!(
                    "Verified native GL pixels, orientation, {drew} draws, backpressure, reuse and release"
                );
                return Ok(());
            }
        }
        panic!(
            "missing native red/blue frames (first={}, draws={drew})",
            saved.is_some()
        );
    }
}
