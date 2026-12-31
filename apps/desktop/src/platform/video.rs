//! The GPUI window owns the presentation endpoint. The renderer may fall
//! back during setup, so the frame actually received decides what to display.
use super::photo_actions::capture::{Cues, Displayed, Plane, Snapshot};
use gpui::{
    App, Bounds, Div, ObjectFit, Pixels, RenderImage, Window, canvas, img, prelude::*, px, size,
};
use iris_media::{Error, Frame, VideoAspect, VideoLayout, VideoOutput};
use std::sync::Arc;

pub(crate) struct Video {
    shown: Displayed,
    image: Option<Arc<RenderImage>>,
    layout: Option<VideoLayout>,
    #[cfg(target_os = "macos")]
    surface: Option<super::macos_surface::VideoSurface>,
}

fn uses_custom_rect(layout: VideoLayout) -> bool {
    layout.aspect() != VideoAspect::Original || layout.zoom() != 1.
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
        self.layer(stage, None)
    }

    /// Album art is rarely exactly square. Crop it rather than leave bars.
    pub(crate) fn compose_cover(&self, square: Div, radius: Pixels) -> Div {
        self.layer(square, Some(radius))
    }

    fn layer(&self, stage: Div, cover: Option<Pixels>) -> Div {
        #[cfg(target_os = "macos")]
        if let Some(surface) = self.surface.as_ref()
            && let Some(native) = surface.visible()
        {
            surface.fit(cover);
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
            let Some(layout) = self.layout.filter(|&layout| uses_custom_rect(layout)) else {
                let image = img(image).size_full();
                return v.child(match cover {
                    Some(radius) => image.rounded(radius).object_fit(ObjectFit::Cover),
                    None => image.object_fit(ObjectFit::Contain),
                });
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

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::{Action, Player, VideoAction};
    use std::{
        sync::mpsc,
        time::{Duration, Instant},
    };

    #[test]
    fn zoomed_original_aspect_uses_custom_software_rect() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("zoom.y4m");
        let mut bytes = b"YUV4MPEG2 W32 H18 F1:1 Ip A1:1 C420jpeg\n".to_vec();
        for _ in 0..2 {
            bytes.extend_from_slice(b"FRAME\n");
            bytes.extend_from_slice(&[128; 32 * 18 + 32 * 18 / 2]);
        }
        std::fs::write(&file, bytes).unwrap();
        let mut player = Player::default();
        let id = player.open(file.clone()).unwrap().id();
        let (tx, rx) = mpsc::sync_channel(1);
        let media = iris_media::Playback::start(id, file, 0, move || {
            let _ = tx.try_send(());
        })
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(6);
        let wait = |accept: &dyn Fn(&iris_media::Update) -> bool| loop {
            assert!(Instant::now() < deadline, "timed out waiting for layout");
            rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            if let Some(delivery) = media.take() {
                let update = delivery.unwrap();
                if accept(&update) {
                    break update;
                }
            }
        };
        let initial = wait(&|u| u.video.is_some());
        assert!(player.observe(id, initial.state));
        let base = initial.video.unwrap();
        assert_eq!(base.aspect(), VideoAspect::Original);
        assert!(!uses_custom_rect(base));

        media
            .send(player.command(Action::Video(VideoAction::ZoomIn)).unwrap())
            .unwrap();
        let zoomed = wait(&|u| u.video.is_some_and(|v| v.zoom() > 1.))
            .video
            .unwrap();
        assert_eq!(zoomed.aspect(), VideoAspect::Original);
        assert!(uses_custom_rect(zoomed));
        assert!(zoomed.fit(320., 180.).unwrap().0 > 320.);

        media
            .send(player.command(Action::Video(VideoAction::ZoomOut)).unwrap())
            .unwrap();
        let reset = wait(&|u| u.video.is_some_and(|v| v.zoom() == 1.))
            .video
            .unwrap();
        assert!(!uses_custom_rect(reset));
        media.shutdown().unwrap();
    }
}
