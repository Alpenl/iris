//! The GPUI window owns the presentation endpoint. The renderer may fall
//! back during setup, so the frame actually received decides what to display.
use super::photo_actions::capture::{Cues, Displayed, Plane, Snapshot};
use gpui::{App, Bounds, Div, ObjectFit, RenderImage, Window, canvas, img, prelude::*, px, size};
use iris_media::{Error, Frame, VideoAspect, VideoLayout, VideoOutput};
use std::sync::Arc;

pub(crate) struct Video {
    shown: Displayed,
    image: Option<Arc<RenderImage>>,
    layout: Option<VideoLayout>,
    #[cfg(target_os = "macos")]
    surface: Option<super::macos_surface::VideoSurface>,
}

impl Video {
    pub(crate) fn attach(_window: &mut Window, _cx: &mut App) -> Self {
        Self {
            shown: Displayed::default(),
            image: None,
            layout: None,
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
        self.shown = Displayed::default();
        self.clear_frame(window);
    }

    fn clear_frame(&mut self, window: &mut Window) {
        self.layout = None;
        #[cfg(target_os = "macos")]
        if let Some(surface) = &mut self.surface {
            surface.set(None, false);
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

    pub(crate) fn layout(&self) -> Option<VideoLayout> {
        self.layout
    }

    /// Lease the very same displayed BGRA buffer for background photo export.
    pub(crate) fn bitmap(&self) -> Option<Arc<RenderImage>> {
        self.image.clone()
    }

    /// Count of active stage GPU textures or native video surfaces held by this window.
    pub(crate) fn texture_count(&self) -> usize {
        #[cfg(target_os = "macos")]
        if self
            .surface
            .as_ref()
            .and_then(|surface| surface.visible())
            .is_some()
        {
            return usize::from(self.image.is_some()) + 1;
        }
        usize::from(self.image.is_some())
    }

    pub(crate) fn present(
        &mut self,
        frame: Frame,
        layout: Option<VideoLayout>,
        window: &mut Window,
    ) -> Result<(), Error> {
        match frame {
            Frame::Bgra {
                width,
                height,
                bgra,
            } => {
                // GPUI expects BGRA bytes in its RGBA container.
                let pixels =
                    image::RgbaImage::from_raw(width, height, bgra).ok_or(Error::Render)?;
                self.clear_frame(window);
                self.image = Some(Arc::new(RenderImage::new([image::Frame::new(pixels)])));
            }
            #[cfg(target_os = "macos")]
            Frame::Surface(frame) => {
                if let Some(old) = self.image.take() {
                    let _ = window.drop_image(old);
                }
                self.surface
                    .as_mut()
                    .ok_or(Error::Surface)?
                    .set(Some(frame), layout.is_some_and(VideoLayout::adjusted));
            }
        }
        self.layout = layout;
        if layout.is_none() {
            self.shown = Displayed::default();
        }
        Ok(())
    }

    pub(crate) fn screenshot(&self, owner: iris_app::LoadId) -> Option<Snapshot> {
        self.shown.snapshot(owner)
    }

    fn plane(&self) -> Option<Plane> {
        #[cfg(target_os = "macos")]
        if let Some(surface) = self.surface.as_ref().and_then(|surface| surface.lease()) {
            return Some(Plane::Surface(surface));
        }
        self.bitmap().map(Plane::Software)
    }

    pub(crate) fn compose_capture(&self, stage: Div, cues: Option<Cues>) -> Div {
        let stage = self.compose(stage);
        self.shown.paint(stage, self.layout, self.plane(), cues)
    }

    pub(crate) fn compose(&self, stage: Div) -> Div {
        #[cfg(target_os = "macos")]
        if let Some(surface) = self.surface.as_ref()
            && let Some(native) = surface.visible()
        {
            // Keep GPUI focus and hit testing above the passive native view.
            let stage = stage
                .child(native.clone())
                .child(gpui::div().absolute().size_full().occlude());
            return match self.layout.filter(|layout| layout.adjusted()) {
                Some(layout) => surface.place(stage, layout),
                None => stage,
            };
        }
        stage.when_some(self.image.clone(), |v, image| {
            let Some(layout) = self
                .layout
                .filter(|layout| layout.aspect() != VideoAspect::Original)
            else {
                return v.child(img(image).size_full().object_fit(ObjectFit::Contain));
            };
            // Override only the destination rectangle. GPUI clips the
            // centered crop and retains the same image atlas entry on resize.
            v.child(
                canvas(
                    |_, _, _| (),
                    move |viewport, (), window, _| {
                        let Some((w, h)) = layout.fit(
                            f32::from(viewport.size.width).into(),
                            f32::from(viewport.size.height).into(),
                        ) else {
                            return;
                        };
                        let rect = Bounds::centered_at(
                            viewport.center(),
                            size(px(w as f32), px(h as f32)),
                        );
                        let _ =
                            window.paint_image(viewport, rect, Default::default(), image, 0, false);
                    },
                )
                .size_full(),
            )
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
