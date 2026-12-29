//! The GPUI window owns the presentation endpoint. The renderer may fall
//! back during setup, so the frame actually received decides what to display.
use gpui::{App, Div, ObjectFit, RenderImage, Window, img, prelude::*};
use iris_media::{Error, Frame, VideoOutput};
use std::sync::Arc;

pub(crate) struct Video {
    image: Option<Arc<RenderImage>>,
    #[cfg(target_os = "macos")]
    surface: Option<super::macos_surface::VideoSurface>,
}

impl Video {
    pub(crate) fn attach(_window: &mut Window, _cx: &mut App) -> Self {
        Self {
            image: None,
            #[cfg(target_os = "macos")]
            surface: super::macos_surface::VideoSurface::attach(_window, _cx),
        }
    }

    pub(crate) fn output(&self) -> VideoOutput {
        #[cfg(target_os = "macos")]
        if self.surface.is_some() {
            return VideoOutput::PreferSurface;
        }
        VideoOutput::Software
    }

    pub(crate) fn clear(&mut self, window: &mut Window) {
        #[cfg(target_os = "macos")]
        if let Some(surface) = &mut self.surface {
            surface.set(None);
        }
        if let Some(old) = self.image.take() {
            // GPUI retires the atlas entry after scenes stop referencing it.
            let _ = window.drop_image(old);
        }
    }

    pub(crate) fn disable_surface(&mut self, window: &mut Window) {
        self.clear(window);
        #[cfg(target_os = "macos")]
        {
            self.surface = None;
        }
    }

    pub(crate) fn present(&mut self, frame: Frame, window: &mut Window) -> Result<(), Error> {
        match frame {
            Frame::Bgra {
                width,
                height,
                bgra,
            } => {
                // GPUI expects BGRA bytes in its RGBA container.
                let pixels =
                    image::RgbaImage::from_raw(width, height, bgra).ok_or(Error::Render)?;
                self.clear(window);
                self.image = Some(Arc::new(RenderImage::new([image::Frame::new(pixels)])));
            }
            #[cfg(target_os = "macos")]
            Frame::Surface(frame) => {
                self.surface
                    .as_mut()
                    .ok_or(Error::Surface)?
                    .set(Some(frame));
            }
        }
        Ok(())
    }

    pub(crate) fn compose(&self, stage: Div) -> Div {
        #[cfg(target_os = "macos")]
        if let Some(native) = self.surface.as_ref().and_then(|s| s.visible()) {
            // Keep GPUI focus and hit testing above the passive native view.
            return stage
                .child(native.clone())
                .child(gpui::div().absolute().size_full().occlude());
        }
        stage.when_some(self.image.clone(), |v, image| {
            v.child(img(image).size_full().object_fit(ObjectFit::Contain))
        })
    }

    #[cfg(feature = "devtools")]
    pub(crate) fn image(&self) -> Option<&RenderImage> {
        self.image.as_deref()
    }

    #[cfg(all(feature = "devtools", target_os = "macos"))]
    pub(crate) fn has_frame(&self) -> bool {
        self.image.is_some() || self.surface.as_ref().and_then(|s| s.visible()).is_some()
    }
}
