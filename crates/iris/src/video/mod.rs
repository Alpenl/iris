//! Platform video surfaces. Each one puts mpv's picture *under* the GPUI
//! window content, so GPUI can paint panels and overlays on top of it.
#![allow(clippy::disallowed_types, clippy::disallowed_methods)]

use anyhow::Result;
use futures::channel::mpsc::UnboundedReceiver;
use iris_app::VideoAttachSlot;
use iris_core::geometry::RectF64;
use iris_core::photo::PhotoBackground;
use iris_core::player::VideoRecoveryHandle;
use iris_mpv::RenderHandle;
use std::sync::Arc;

use crate::platform::PhotoPixels;

/// Notification emitted after a GPU surface reset and rebuild completes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct VideoReset {
    /// True when the video worker captured the active video track and queued `restore_vid`.
    pub(crate) restored_vid: bool,
    pub(crate) photo_failed: bool,
}

/// Rectangles use top-left logical viewport coordinates. The opaque black
/// clip covers stale video. A selected background only fills the image area.
#[derive(Clone)]
pub(crate) struct PhotoPlane {
    pub pixels: Arc<PhotoPixels>,
    pub background: Option<Arc<PhotoPixels>>,
    pub clip: RectF64,
    pub rect: RectF64,
    pub orientation: iris_core::geometry::OrientationTransform,
}

/// One texel per square, magnified by the compositor using nearest sampling.
/// Neither zoom nor animation changes this allocation (at most 64 KiB).
pub(crate) fn photo_background_pixels(mode: PhotoBackground) -> Result<Option<Arc<PhotoPixels>>> {
    let edge = match mode {
        PhotoBackground::Dark => return Ok(None),
        PhotoBackground::Light => 1,
        PhotoBackground::Checker => 128,
    };
    let shades = mode.shades();
    let grid = image::RgbaImage::from_fn(edge, edge, |x, y| {
        let shade = shades[((x ^ y) & 1) as usize];
        image::Rgba([shade, shade, shade, 255])
    });
    crate::platform::photo_from_rgba(grid)
        .map(Some)
        .ok_or_else(|| anyhow::anyhow!("unable to allocate photo background"))
}

impl PhotoPlane {
    fn same_background(&self, other: &Self) -> bool {
        match (&self.background, &other.background) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// Crop the square backing surface instead of stretching its cells or
    /// allocating an image-sized bitmap for panoramas and extreme zoom.
    fn background_layout(&self) -> Option<(&Arc<PhotoPixels>, RectF64, f64)> {
        let texture = self.background.as_ref()?;
        let visible = self.rect.intersect(self.clip);
        let side = (f64::from(texture.size.0) * 16.)
            .max(self.clip.w)
            .max(self.clip.h);
        (!visible.is_empty()).then_some((texture, visible, side))
    }
}

impl PartialEq for PhotoPlane {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.pixels, &other.pixels)
            && self.same_background(other)
            && self.clip == other.clip
            && self.rect == other.rect
            && self.orientation == other.orientation
    }
}

/// Shared contract implemented by both the macOS (`CAOpenGLLayer`) and Windows
/// (`D3D11` + `DirectComposition`) video surface backends so signature drift is
/// caught at compile time on either platform.
pub(super) trait VideoSurfaceBackend: Sized {
    fn attach(
        window: &gpui::Window,
        mpv: RenderHandle,
        recovery: VideoRecoveryHandle,
    ) -> Result<(Self, UnboundedReceiver<VideoReset>)>;

    fn request_redraw(&self);

    /// Keep GPUI's cover while a native photo is being replaced by the
    /// first committed mpv buffer on a separately composed surface.
    fn awaiting_photo_present(&self) -> bool {
        false
    }

    fn set_frame(&self, x: f64, y: f64, w: f64, h: f64);

    fn set_scale(&mut self, scale: f64);

    fn set_photos(&mut self, planes: &[PhotoPlane]) -> bool;

    /// True when the backend owns the opaque cover over unloaded media.
    /// Other surfaces use the regular GPUI viewport background.
    fn set_loading_cover(&mut self, _color: Option<gpui::Rgba>) -> bool {
        false
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    fn debug_force_device_reset(&self) -> bool;
}

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
type PlatformVideoSurface = mac::MacVideoSurface;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
type PlatformVideoSurface = windows::WinVideoSurface;

struct SurfaceAdapter<B: VideoSurfaceBackend>(B);

impl<B: VideoSurfaceBackend> SurfaceAdapter<B> {
    fn set_loading_cover(&mut self, color: Option<gpui::Rgba>) -> bool {
        self.0.set_loading_cover(color)
    }

    fn set_frame(&self, x: f64, y: f64, w: f64, h: f64) {
        self.0.set_frame(x, y, w, h);
    }

    fn set_scale(&mut self, scale: f64) {
        self.0.set_scale(scale);
    }

    fn set_photos(&mut self, planes: &[PhotoPlane]) -> bool {
        self.0.set_photos(planes)
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    fn debug_force_device_reset(&self) -> bool {
        self.0.debug_force_device_reset()
    }
}

pub(crate) struct VideoSurface(SurfaceAdapter<PlatformVideoSurface>);

impl VideoSurface {
    pub(crate) fn awaiting_photo_present(&self) -> bool {
        let SurfaceAdapter(backend) = &self.0;
        backend.awaiting_photo_present()
    }

    pub(crate) fn request_redraw(&self) {
        let SurfaceAdapter(backend) = &self.0;
        backend.request_redraw();
    }

    pub(crate) fn set_loading_cover(&mut self, color: Option<gpui::Rgba>) -> bool {
        self.0.set_loading_cover(color)
    }

    pub(crate) fn set_photos(&mut self, planes: &[PhotoPlane]) -> bool {
        self.0.set_photos(planes)
    }
    pub(crate) fn set_frame(&self, x: f64, y: f64, w: f64, h: f64) {
        self.0.set_frame(x, y, w, h);
    }

    pub(crate) fn set_scale(&mut self, scale: f64) {
        self.0.set_scale(scale);
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(crate) fn debug_force_device_reset(&self) -> bool {
        self.0.debug_force_device_reset()
    }
}

pub(crate) fn attach(
    window: &gpui::Window,
    slot: VideoAttachSlot<'_>,
) -> Result<(VideoSurface, UnboundedReceiver<VideoReset>)> {
    let session = slot.session();
    let (backend, rx) =
        PlatformVideoSurface::attach(window, session.render_handle(), session.video_recovery())?;
    Ok((VideoSurface(SurfaceAdapter(backend)), rx))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::Arc;

    use anyhow::Result;
    use futures::channel::mpsc::{UnboundedReceiver, unbounded};
    use iris_core::geometry::{OrientationTransform, RectF64};
    use iris_core::photo::PhotoBackground;
    use iris_core::player::VideoRecoveryHandle;
    use iris_mpv::RenderHandle;

    use super::{
        PhotoPlane, SurfaceAdapter, VideoReset, VideoSurfaceBackend, photo_background_pixels,
    };

    #[test]
    fn backgrounds_share_photo_pixels_and_never_fill_the_letterbox_or_other_pane() {
        let clip = RectF64 {
            x: 400.,
            y: 0.,
            w: 400.,
            h: 300.,
        };
        let pixels = crate::platform::photo_from_rgba(image::RgbaImage::from_pixel(
            2,
            1,
            image::Rgba([255, 0, 0, 128]),
        ))
        .unwrap();
        let original = PhotoPlane {
            pixels,
            background: photo_background_pixels(PhotoBackground::Dark).unwrap(),
            clip,
            rect: RectF64 {
                x: 300.,
                y: 50.,
                w: 600.,
                h: 200.,
            },
            orientation: OrientationTransform::IDENTITY,
        };
        assert!(original.background_layout().is_none());
        for (mode, edge) in [(PhotoBackground::Light, 1), (PhotoBackground::Checker, 128)] {
            let plane = PhotoPlane {
                background: photo_background_pixels(mode).unwrap(),
                ..original.clone()
            };
            assert!(plane != original);
            assert!(Arc::ptr_eq(&original.pixels, &plane.pixels));
            let (texture, visible, side) = plane.background_layout().unwrap();
            assert_eq!(texture.size, (edge, edge));
            assert_eq!(
                visible,
                RectF64 {
                    y: 50.,
                    h: 200.,
                    ..clip
                }
            );
            let zoom = PhotoPlane {
                rect: RectF64 {
                    x: -4000.,
                    y: -8000.,
                    w: 16000.,
                    h: 16000.,
                },
                ..plane.clone()
            };
            let (cached, full, same_side) = zoom.background_layout().unwrap();
            assert_eq!((full, same_side), (clip, side));
            assert!(Arc::ptr_eq(texture, cached));
        }
    }

    #[derive(Default)]
    struct MockBackend {
        redraws: Cell<u32>,
        frame: Cell<[f64; 4]>,
        scale: f64,
    }

    impl VideoSurfaceBackend for MockBackend {
        fn attach(
            _window: &gpui::Window,
            _mpv: RenderHandle,
            _recovery: VideoRecoveryHandle,
        ) -> Result<(Self, UnboundedReceiver<VideoReset>)> {
            Ok((Self::default(), unbounded().1))
        }

        fn set_photos(&mut self, planes: &[super::PhotoPlane]) -> bool {
            planes.is_empty()
        }

        fn request_redraw(&self) {
            self.redraws.set(self.redraws.get() + 1);
        }

        fn set_frame(&self, x: f64, y: f64, w: f64, h: f64) {
            self.frame.set([x, y, w, h]);
            self.request_redraw();
        }

        fn set_scale(&mut self, scale: f64) {
            self.scale = scale;
            self.request_redraw();
        }

        #[cfg(any(debug_assertions, feature = "devtools"))]
        fn debug_force_device_reset(&self) -> bool {
            true
        }
    }

    #[test]
    fn video_surface_delegates_through_shared_backend_trait() {
        let mut surface = SurfaceAdapter(MockBackend::default());
        surface.set_frame(10.0, 20.0, 1280.0, 720.0);
        surface.set_scale(1.75);
        assert_eq!(surface.0.frame.get(), [10.0, 20.0, 1280.0, 720.0]);
        assert_eq!(surface.0.scale, 1.75);
        assert_eq!(surface.0.redraws.get(), 2);
        #[cfg(any(debug_assertions, feature = "devtools"))]
        assert!(surface.debug_force_device_reset());
    }
}
