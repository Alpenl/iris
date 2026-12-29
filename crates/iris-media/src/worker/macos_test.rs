//! Exercise the worker's own renderer and load options. The normal test only
//! needs a Y4M fixture. Explicit hardware validation also needs ffmpeg/libx264.
#![cfg(test)]
use super::*;
use crate::{Frame, VideoOutput};
use std::collections::HashSet;
use std::process::Command;

#[derive(Default)]
struct Sample {
    size: Option<(u32, u32)>,
    surfaces: HashSet<*mut std::ffi::c_void>,
    renders: Vec<Duration>,
    drop_vo: Option<i64>,
    drop_decode: Option<i64>,
    hardware: Option<String>,
}

fn measure(path: &Path, output: VideoOutput) -> Sample {
    let client = Arc::new(open(0.into()).unwrap());
    for (id, name, format) in [
        (50, "hwdec-current", Format::Str),
        (51, "frame-drop-count", Format::Int),
        (52, "decoder-frame-drop-count", Format::Int),
    ] {
        client.observe_property(id, name, format).unwrap();
    }
    let mut renderer = Renderer::new(RenderHandle::new(client.clone()), output).unwrap();
    renderer.load(&client, path.to_str().unwrap()).unwrap();
    let mut capture = Sample::default();
    let mut current = Observed::default();
    let mut lease = None;
    let deadline = Instant::now() + Duration::from_secs(24);
    while !current.state.ended {
        assert!(Instant::now() < deadline, "media failed to finish");
        while let Some(event) = client.wait_event(0.0) {
            match event {
                Event::PropertyChange {
                    id: 50,
                    value: Value::Str(name),
                    ..
                } => capture.hardware = Some(name),
                Event::PropertyChange {
                    id: 51,
                    value: Value::Int(n),
                    ..
                } => capture.drop_vo = Some(n),
                Event::PropertyChange {
                    id: 52,
                    value: Value::Int(n),
                    ..
                } => capture.drop_decode = Some(n),
                event => current.event(event).unwrap(),
            }
        }
        let now = Instant::now();
        let size = current.size(renderer.limit());
        if let Some(frame) = renderer.present(size, false, now).unwrap() {
            capture.renders.push(now.elapsed());
            capture.size = size;
            if let Frame::Surface(surface) = frame {
                capture.surfaces.insert(surface.as_ptr());
                lease = Some(surface);
            }
        }
        thread::park_timeout(Duration::from_millis(12));
    }
    let presented = lease.is_some();
    assert_eq!(presented, !capture.surfaces.is_empty());
    assert!(capture.surfaces.len() <= 4);
    let times = &mut capture.renders;
    assert!(
        times.len() >= 30,
        "too few updates to compare: {}",
        times.len()
    );
    // The first render can allocate the target and prepare shaders.
    // Keep that cost separate from long-tail variations after startup.
    let frame_period = Duration::from_secs(1) / 30;
    let over_budget = times[1..].iter().filter(|&&t| t > frame_period).count();
    eprintln!(
        "first={:?}, later max={:?}, later calls over 1/30 s={over_budget}/{}",
        times[0],
        times[1..].iter().max().unwrap(),
        times.len() - 1
    );
    times.sort_unstable();
    eprintln!(
        "renderer {output:?}, size={:?}, hwdec={:?}, VO drops={:?}, decoder drops={:?}, renders={}, unique surfaces={}, render p50={:?} p95={:?} p99={:?} max={:?}",
        capture.size,
        capture.hardware,
        capture.drop_vo,
        capture.drop_decode,
        times.len(),
        capture.surfaces.len(),
        times[times.len() / 2],
        times[times.len() * 95 / 100],
        times[times.len() * 99 / 100],
        times.last().unwrap()
    );
    capture
}

#[test]
fn synthetic_surface_delivery_and_explicit_hardware_probe() {
    let dir = tempfile::tempdir().unwrap();
    if std::env::var_os("IRIS_TEST_REQUIRE_SURFACE").is_none() {
        // Exercise the available backend even on runners without an accelerated GPU.
        let path = dir.path().join("probe.y4m");
        let mut bytes = b"YUV4MPEG2 W64 H32 F30:1 Ip A1:1 C420jpeg\n".to_vec();
        for n in 0..60 {
            bytes.extend_from_slice(b"FRAME\n");
            bytes.extend_from_slice(&[n + 60; 64 * 32]);
            bytes.extend_from_slice(&[128; 64 * 16]);
        }
        std::fs::write(&path, bytes).unwrap();
        measure(&path, VideoOutput::PreferSurface);
        return;
    }
    let path = encode(dir.path(), "1280x720", 3);
    let software = measure(&path, VideoOutput::Software);
    assert!(software.surfaces.is_empty());
    assert_eq!(software.hardware.as_deref(), Some("no"));
    assert_eq!(software.size, Some((1280, 720)));
    for (input, size) in [
        (path, (1280, 720)),
        (encode(dir.path(), "3840x2160", 8), (3840, 2160)),
    ] {
        let native = measure(&input, VideoOutput::PreferSurface);
        assert_eq!(native.size, Some(size));
        assert!((2..=4).contains(&native.surfaces.len()));
        assert_eq!(native.hardware.as_deref(), Some("videotoolbox"));
        assert!(native.drop_vo.is_some() && native.drop_decode.is_some());
    }
}

fn encode(dir: &Path, size: &str, seconds: u8) -> std::path::PathBuf {
    let path = dir.join(format!("probe-{size}.mp4"));
    let result = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc2=size={size}:rate=30:duration={seconds}"),
            "-an",
            "-pix_fmt",
            "yuv420p",
            "-threads",
            "3",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(result.success());
    path
}

#[test]
fn only_one_context_and_bounded_retry_even_while_paused() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("held.mkv");
    std::fs::write(&file, crate::timeline::CLIP).unwrap();
    let create = || {
        let client = Arc::new(open(0.into()).unwrap());
        client.set_property_string("pause", "yes").unwrap();
        let mut renderer = Renderer::new(
            RenderHandle::new(client.clone()),
            VideoOutput::PreferSurface,
        )
        .unwrap();
        assert!(
            renderer
                .present(Some((64, 32)), true, Instant::now())
                .unwrap()
                .is_none()
        );
        renderer.load(&client, file.to_str().unwrap()).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(
                Instant::now() < until,
                "no decoded image before saturation test"
            );
            while let Some(event) = client.wait_event(0.0) {
                assert!(!matches!(event, Event::EndFile { .. } | Event::Shutdown));
            }
            if renderer
                .present(Some((64, 32)), false, Instant::now())
                .unwrap()
                .is_some()
            {
                return renderer;
            }
            thread::park_timeout(Duration::from_millis(10));
        }
    };
    let mut primary = create();
    let size = Some((64, 32));
    let mut other = create();
    let now = Instant::now();
    // A second CGL context would displace the first one on this worker.
    assert!(matches!(
        other.present(size, true, now),
        Ok(Some(Frame::Bgra { .. }))
    ));
    drop(other);
    if let Some(Frame::Bgra { .. }) = primary.present(size, true, now).unwrap() {
        assert!(std::env::var_os("IRIS_TEST_REQUIRE_SURFACE").is_none());
        return;
    }
    let mut retained = Vec::new();
    for _ in 0..4 {
        let frame = primary.present(size, true, now).unwrap().unwrap();
        assert!(matches!(frame, Frame::Surface(_)));
        retained.push(frame);
    }
    assert!(primary.present(size, true, now).unwrap().is_none());
    assert!(primary.pending());
    retained.pop();
    // No new frame or redraw is required to recover the last paused image.
    retained.push(primary.present(size, false, now).unwrap().unwrap());
    assert!(!primary.pending());
    assert!(primary.present(size, true, now).unwrap().is_none());
    let later = now + Duration::from_secs(30);
    assert!(primary.present(None, false, later).unwrap().is_none());
    assert!(!primary.pending(), "hidden views must not time out");
    assert!(primary.present(size, true, later).unwrap().is_none());
    assert!(matches!(
        primary.present(size, false, later + Duration::from_secs(15)),
        Err(Error::Surface)
    ));
    drop(primary);
    let mut resumed = create();
    assert!(matches!(
        resumed.present(size, true, now),
        Ok(Some(Frame::Surface(_)))
    ));
}
