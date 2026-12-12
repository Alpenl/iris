//! Per-window photograph controls. A comparison pins the visible pixels and
//! their orientation. B remains the only active media and annotation target.
use gpui::{Context, Window};
use iris_app::StepAction;
use iris_core::geometry::{ImageView, OrientationTransform};
use iris_core::library::Kind;
use iris_core::photo::PhotoBackground;

use super::WindowShell;
use super::native_photo::Frame;

pub(super) struct Reference {
    pub frame: Frame,
    pub orientation: OrientationTransform,
    pub requested: u32,
}

impl WindowShell {
    pub(super) fn set_photo_background(
        &mut self,
        mode: PhotoBackground,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.photo_ready() {
            return false;
        }
        if mode == self.playback_view().photo_background() {
            return true;
        }
        let result = crate::video::photo_background_pixels(mode).and_then(|texture| {
            self.app.playback_mut().set_photo_background(mode)?;
            Ok(texture)
        });
        let Ok(texture) = result else {
            self.show_toast(
                self.ui_locale().pick(
                    "无法更改透明背景",
                    "Could not change transparency background",
                ),
                cx,
            );
            return false;
        };
        self.photos.background = texture;
        self.sync_native_photo(cx);
        self.notify_ui(cx);
        true
    }

    pub(super) fn toggle_keep_photo_view(&mut self, cx: &mut Context<Self>) {
        if self.playback_view().kind() != Some(Kind::Photo) {
            return;
        }
        self.photos.keep_view = !self.photos.keep_view;
        let loc = self.ui_locale();
        self.show_osd(
            if self.photos.keep_view {
                loc.pick("翻页保持缩放和位置", "Keep zoom and position")
            } else {
                loc.pick("翻页恢复默认缩放", "Reset zoom on page turns")
            },
            cx,
        );
        self.notify_ui(cx);
    }

    pub(super) fn toggle_native_photos(&mut self, cx: &mut Context<Self>) {
        if self.media_load_pending() || self.playback_view().kind() != Some(Kind::Photo) {
            return;
        }
        let enable = !self.photos.enabled();
        self.photos.prefer_native = Some(enable);
        if !enable {
            self.photos.reference = None;
        }
        if !self.native_photo_required()
            && enable != self.playback_view().native_photo_rotation().is_some()
        {
            self.switch_photo_backend(enable, cx);
        } else {
            self.sync_viewport_effects(cx);
            self.notify_ui(cx);
        }
    }

    pub(super) fn can_compare_photos(&self) -> bool {
        self.comparison_target().is_some()
    }

    fn comparison_target(&self) -> Option<StepAction> {
        let session = self.playback_view();
        if !session.state().loaded
            || session.is_failed()
            || !self.image_geometry_ready()
            || !self.photos.reusable
            || self.settings().privacy_mode
            || self.media_load_pending()
        {
            return None;
        }
        self.app.photo_compare_target()
    }

    pub(super) fn toggle_photo_compare(&mut self, cx: &mut Context<Self>) {
        if self.photos.reference.take().is_some() {
            if !self.photo_animated() {
                self.photos.cancel();
            }
            if !self.native_photo_required() && !self.photos.enabled() {
                if let Some(pending) = self.playback().pending_path().map(ToOwned::to_owned) {
                    self.open_path(&pending, cx);
                } else if !self.media_load_pending()
                    && self.playback_view().native_photo_rotation().is_some()
                {
                    self.switch_photo_backend(false, cx);
                }
            }
            self.sync_viewport_effects(cx);
            self.notify_ui(cx);
            return;
        }
        let Some(target) = self.comparison_target() else {
            if self.playback_view().kind() == Some(Kind::Photo) && !self.media_load_pending() {
                self.show_toast(
                    self.ui_locale().pick(
                        "请在普通模式下比较同一文件夹中的两张照片",
                        "Compare two photos from the same local folder outside private mode",
                    ),
                    cx,
                );
            }
            return;
        };
        self.stop_slideshow();
        self.end_photo_peek(None, cx);
        if let Some(reference) = self.photos.pin(self.photo_plane().map(|p| p.orientation)) {
            self.photos.reference = Some(reference);
            self.photos.direction = 1;
            self.apply_step_action(target, true, cx);
        } else if self.playback_view().native_photo_rotation().is_none() {
            // A compare request on the standard viewer first decodes the
            // actual reference. Superseding this open must also cancel pinning.
            self.switch_photo_backend(true, cx);
            self.photos.compare_pending = Some(self.playback().load_generation());
        }
    }

    pub(super) fn begin_photo_peek(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.photos.peek.is_some()
            || self.playback_view().kind() != Some(Kind::Photo)
            || !self.image_geometry_ready()
            || self.media_load_pending()
            || !self.playback_view().state().loaded
            || self.playback_view().is_failed()
        {
            return;
        }
        let Some(binding) =
            iris_core::keymap::gpui_binding(&self.keymap().effective_key("photo_peek"))
                .and_then(|binding| gpui::Keystroke::parse(&binding).ok())
        else {
            return;
        };
        let previous = self.active().image;
        self.photos.peek = Some((binding.key, previous));
        if previous.zoomed() {
            self.active_mut().image.reset();
            self.apply_image_change(previous, cx);
        } else {
            let position = window.mouse_position();
            let inside = self
                .active()
                .rect
                .get()
                .is_some_and(|rect| rect.contains_point(position));
            self.toggle_image_size_at(inside.then_some(position), window, cx);
        }
    }

    pub(super) fn end_photo_peek(&mut self, key: Option<&str>, cx: &mut Context<Self>) {
        if self
            .photos
            .peek
            .as_ref()
            .is_some_and(|(held, _)| key.is_none_or(|key| key == held))
            && let Some((_, mut saved)) = self.photos.peek.take()
            && self.playback_view().kind() == Some(Kind::Photo)
        {
            let previous = self.active().image;
            let (viewport, media) = self.image_geometry();
            saved.sync_photo_viewport(viewport, media, self.photo_backing_scale());
            self.active_mut().image = saved;
            self.apply_image_change(previous, cx);
        }
    }

    pub(super) fn view_for_photo_turn(
        &self,
        item: &iris_core::player::Prepared,
    ) -> Option<ImageView> {
        let session = self.playback_view();
        let same_album = session
            .current()?
            .parent()
            .is_some_and(|folder| folder == item.folder());
        let keep = (self.photos.keep_view || self.photos.comparing())
            && !self.catalog_ui.slideshow.is_active();
        (same_album
            && keep
            && item.kind() == Some(Kind::Photo)
            && session.kind() == Some(Kind::Photo)
            && !session.is_failed())
        .then_some(self.active().image)
    }
}
