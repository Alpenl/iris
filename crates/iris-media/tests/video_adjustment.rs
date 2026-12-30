//! Verify actual output. The software renderer accepts native equalizer
//! properties without applying them, so option readback alone cannot pass.
use iris_core::{Action, Receipt, Session, State, VideoAdjustments};
use iris_media::{Frame, Playback, VideoOutput};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

type Patches = [[u8; 3]; 2];

fn bars() -> Vec<u8> {
    let mut data = b"YUV4MPEG2 W64 H32 F25:1 Ip A1:1 C420jpeg XCOLORRANGE=LIMITED\n".to_vec();
    for _ in 0..50 {
        data.extend_from_slice(b"FRAME\n");
        for _ in 0..32 {
            data.extend([70; 32]);
            data.extend([170; 32]);
        }
        for (left, right) in [(100, 155), (155, 100)] {
            for _ in 0..16 {
                data.extend([left; 16]);
                data.extend([right; 16]);
            }
        }
    }
    data
}

#[cfg(target_os = "macos")]
mod surface {
    use iris_media::SurfaceFrame;
    use std::{ffi::c_void, ptr};

    type Handle = *mut c_void;
    const READ_ONLY: u32 = 1;

    #[link(name = "IOSurface", kind = "framework")]
    unsafe extern "C" {
        fn IOSurfaceLock(surface: Handle, options: u32, seed: *mut u32) -> i32;
        fn IOSurfaceUnlock(surface: Handle, options: u32, seed: *mut u32) -> i32;
        fn IOSurfaceGetBaseAddress(surface: Handle) -> *const u8;
        fn IOSurfaceGetWidth(surface: Handle) -> usize;
        fn IOSurfaceGetHeight(surface: Handle) -> usize;
        fn IOSurfaceGetBytesPerElement(surface: Handle) -> usize;
        fn IOSurfaceGetBytesPerRow(surface: Handle) -> usize;
        fn IOSurfaceGetPixelFormat(surface: Handle) -> u32;
        fn IOSurfaceGetPlaneCount(surface: Handle) -> usize;
        fn IOSurfaceGetAllocSize(surface: Handle) -> usize;
    }

    struct Lock<'a>(&'a SurfaceFrame);
    impl Drop for Lock<'_> {
        fn drop(&mut self) {
            // SAFETY: the frame lease outlives this read-only lock.
            let code = unsafe { IOSurfaceUnlock(self.0.as_ptr(), READ_ONLY, ptr::null_mut()) };
            assert_eq!(code, 0);
        }
    }

    pub(super) fn patches(frame: &SurfaceFrame) -> super::Patches {
        let raw = frame.as_ptr();
        assert!(!raw.is_null());
        // SAFETY: the renderer has completed this lease. Validate its packed
        // BGRA layout and bounds before copying only the two BGR samples.
        unsafe {
            assert_eq!(IOSurfaceLock(raw, READ_ONLY, ptr::null_mut()), 0);
            let _lock = Lock(frame);
            assert_eq!(IOSurfaceGetPlaneCount(raw), 0);
            assert_eq!((IOSurfaceGetWidth(raw), IOSurfaceGetHeight(raw)), (64, 32));
            assert_eq!(IOSurfaceGetBytesPerElement(raw), 4);
            assert_eq!(IOSurfaceGetPixelFormat(raw), u32::from_be_bytes(*b"BGRA"));
            let stride = IOSurfaceGetBytesPerRow(raw);
            assert!(
                stride >= 64 * 4 && stride.checked_mul(32).unwrap() <= IOSurfaceGetAllocSize(raw)
            );
            let bytes = IOSurfaceGetBaseAddress(raw);
            assert!(!bytes.is_null());
            [16, 48].map(|x| *bytes.add(16 * stride + x * 4).cast::<[u8; 3]>())
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Picture {
    native: bool,
    bgr: Patches,
}

impl Picture {
    fn sample(frame: &Frame) -> Self {
        match frame {
            Frame::Bgra {
                width,
                height,
                bgra,
            } => {
                assert_eq!((*width, *height), (64, 32));
                Self {
                    native: false,
                    bgr: [16, 48].map(|x| {
                        let start = 4 * (64 * 16 + x);
                        bgra[start..start + 3].try_into().unwrap()
                    }),
                }
            }
            #[cfg(target_os = "macos")]
            Frame::Surface(frame) => Self {
                native: true,
                bgr: surface::patches(frame),
            },
        }
    }

    fn check(self, expected: Patches) {
        for (actual, reference) in self
            .bgr
            .into_iter()
            .flatten()
            .zip(expected.into_iter().flatten())
        {
            assert!(
                actual.abs_diff(reference) < 5,
                "{self:?}, expected {expected:?}"
            );
        }
    }
}

struct Video {
    player: Playback,
    wake: mpsc::Receiver<()>,
    session: Session,
    directory: tempfile::TempDir,
}

impl Video {
    fn open(output: VideoOutput) -> (Self, Picture) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("bars.y4m");
        std::fs::write(&path, bars()).unwrap();
        let mut session = Session::default();
        let id = session.begin().unwrap();
        let (tx, wake) = mpsc::sync_channel(1);
        let player = Playback::start_with_output(
            id,
            path,
            0.into(),
            iris_media::PlaybackOptions::new(output),
            move || {
                let _ = tx.try_send(());
            },
        )
        .unwrap();
        let mut video = Self {
            player,
            wake,
            session,
            directory,
        };
        let first = video
            .wait(None, |s, p| {
                s.can_step_frames
                    && s.duration.is_some()
                    && p.is_some_and(|p| !p.native || s.video_adjustments.is_some())
            })
            .unwrap();
        first.check([[6, 52, 105], [233, 192, 134]]);
        let pause = video.session.command(Action::Toggle).unwrap();
        video.player.send(pause).unwrap();
        video.wait(Some(Receipt::Applied(pause)), |s, _| s.paused && !s.ended);
        (video, first)
    }

    fn wait(
        &mut self,
        expected: Option<Receipt>,
        ready: impl Fn(State, Option<Picture>) -> bool,
    ) -> Option<Picture> {
        let deadline = Instant::now() + Duration::from_secs(7);
        let mut received = expected.is_none();
        let mut picture = None;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "timeout waiting for {expected:?}");
            self.wake.recv_timeout(remaining).unwrap();
            let Some(delivery) = self.player.take() else {
                continue;
            };
            let update = delivery.unwrap();
            assert_eq!(update.id, self.player.id());
            assert!(self.session.observe(update.id, update.state));
            if let Some(frame) = update.frame.as_ref() {
                picture = Some(Picture::sample(frame));
            }
            for receipt in update.receipts {
                assert!(!received);
                assert_eq!(Some(receipt), expected);
                if let Receipt::Applied(cmd) = receipt
                    && let Action::VideoAdjust(settings) = cmd.action()
                {
                    assert!(update.frame.is_some(), "receipt needs a new picture");
                    assert_eq!(update.state.video_adjustments, Some(settings));
                }
                received = true;
            }
            if received && ready(update.state, picture) {
                return picture;
            }
        }
    }

    fn stale_choice_and_seek(&mut self, baseline: Picture) {
        let state = self.session.state();
        let mut stale = state.video_adjustments.unwrap_or_default();
        stale.revision += 1;
        let target = Action::VideoAdjust(VideoAdjustments {
            brightness: 30,
            ..stale
        });
        assert!(self.session.command(target).is_none());
        // Simulate a request already validated against an obsolete menu.
        assert!(self.session.observe(
            self.player.id(),
            State {
                video_adjustments: Some(stale),
                ..state
            }
        ));
        let command = self.session.command(target).unwrap();
        self.player.send(command).unwrap();
        self.wait(Some(Receipt::Rejected(command)), |_, _| true);
        assert_eq!(
            self.session.state().video_adjustments,
            state.video_adjustments
        );
        let at = Duration::from_millis(400);
        let seek = self.session.command(Action::Seek(at)).unwrap();
        self.player.send(seek).unwrap();
        let next = self
            .wait(Some(Receipt::Applied(seek)), |s, p| {
                p.is_some() && s.paused && s.position.abs_diff(at) <= Duration::from_millis(40)
            })
            .unwrap();
        assert_eq!(next.native, baseline.native);
        next.check(baseline.bgr);
    }

    fn close(self) {
        self.player.shutdown().unwrap();
        self.directory.close().unwrap();
    }
}

#[test]
fn software_output_rejects_native_controls_and_preserves_the_paused_movie() {
    let (mut video, baseline) = Video::open(VideoOutput::Software);
    assert!(!baseline.native);
    assert!(video.session.state().video_adjustments.is_none());
    video.stale_choice_and_seek(baseline);
    video.close();
}

#[cfg(target_os = "macos")]
#[test]
fn native_adjustments_require_new_surface_pixels_and_a_confirmed_reset_or_explicit_fallback() {
    let (mut video, baseline) = Video::open(VideoOutput::PreferSurface);
    if baseline.native {
        let state = video.session.state();
        let revision = state.video_adjustments.unwrap().revision;
        for ([brightness, contrast, saturation, gamma], expected) in [
            ([30, 0, 0, 0], [[83, 129, 182], [255, 255, 211]]),
            ([0, 30, 0, 0], [[8, 68, 137], [255, 249, 174]]),
            ([0, 0, 30, 0], [[0, 49, 118], [249, 195, 121]]),
            ([0, 0, 0, 30], [[35, 109, 159], [243, 219, 181]]),
            ([-10, 8, -4, 2], [[0, 34, 90], [225, 183, 125]]),
            ([0, 0, 0, 0], baseline.bgr),
        ] {
            let target = VideoAdjustments {
                revision,
                brightness,
                contrast,
                saturation,
                gamma,
            };
            let command = video.session.command(Action::VideoAdjust(target)).unwrap();
            video.player.send(command).unwrap();
            let next = video
                .wait(Some(Receipt::Applied(command)), |_, _| true)
                .unwrap();
            assert!(next.native && video.session.state().paused);
            assert_eq!(video.session.state().position, state.position);
            next.check(expected);
        }
        // A hidden output cannot acknowledge an unseen picture. Showing
        // the same paused movie again must reveal the confirmed reset.
        video.player.set_visible(false);
        let hidden = VideoAdjustments {
            revision,
            brightness: 30,
            ..VideoAdjustments::default()
        };
        let command = video.session.command(Action::VideoAdjust(hidden)).unwrap();
        video.player.send(command).unwrap();
        video.wait(Some(Receipt::Rejected(command)), |_, _| true);
        assert_eq!(
            video.session.state().video_adjustments,
            state.video_adjustments
        );
        video.player.set_visible(true);
        let shown = video.wait(None, |s, p| s.paused && p.is_some()).unwrap();
        assert!(shown.native);
        shown.check(baseline.bgr);
    } else {
        assert!(
            std::env::var_os("IRIS_TEST_REQUIRE_SURFACE").is_none(),
            "native output required"
        );
        assert!(video.session.state().video_adjustments.is_none());
    }
    video.stale_choice_and_seek(baseline);
    video.close();
}
