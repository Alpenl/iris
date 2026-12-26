//! Per-window photograph controls. A comparison pins the visible pixels and
//! their orientation. B remains the only active media and annotation target.
use gpui::{Context, Keystroke, Window};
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

/// Snapshot held while the user presses and holds `photo_peek`.
///
/// Captures the binding key/modifiers (so releasing Shift or the unshifted key
/// never leaves peek stuck) as well as the peek baseline view & orientation (so
/// rotating, flipping, fitting, or zooming during peek invalidates the snapshot
/// instead of clobbering the user's mutation on key-up).
#[derive(Clone, Debug)]
pub(super) struct PhotoPeek {
    key: String,
    requires_shift: bool,
    requires_control: bool,
    requires_alt: bool,
    requires_platform: bool,
    saved: ImageView,
    orientation: OrientationTransform,
    viewport_snapshot: ([f64; 2], f64),
    expected_zoom: f64,
    expected_fits_width: bool,
}

fn unshifted_us_symbol(key: &str) -> Option<&'static str> {
    Some(match key {
        "!" => "1",
        "@" => "2",
        "#" => "3",
        "$" => "4",
        "%" => "5",
        "^" => "6",
        "&" => "7",
        "*" => "8",
        "(" => "9",
        ")" => "0",
        "_" => "-",
        "+" => "=",
        "{" => "[",
        "}" => "]",
        "|" => "\\",
        ":" => ";",
        "\"" => "'",
        "<" => ",",
        ">" => ".",
        "?" => "/",
        "~" => "`",
        _ => return None,
    })
}

impl PhotoPeek {
    fn from_keystroke(
        binding: &Keystroke,
        saved: ImageView,
        peeking: ImageView,
        orientation: OrientationTransform,
        viewport_snapshot: ([f64; 2], f64),
    ) -> Self {
        let shifted_symbol = unshifted_us_symbol(&binding.key).is_some()
            || binding.key.chars().any(char::is_uppercase);
        Self {
            key: binding.key.clone(),
            requires_shift: binding.modifiers.shift || shifted_symbol,
            requires_control: binding.modifiers.control,
            requires_alt: binding.modifiers.alt,
            requires_platform: binding.modifiers.platform,
            saved,
            orientation,
            viewport_snapshot,
            expected_zoom: peeking.zoom,
            expected_fits_width: peeking.fits_width(),
        }
    }

    pub(super) fn matches_key_up(&self, released_key: &str) -> bool {
        if released_key.eq_ignore_ascii_case(&self.key) {
            return true;
        }
        if unshifted_us_symbol(&self.key)
            .is_some_and(|base| released_key.eq_ignore_ascii_case(base))
            || unshifted_us_symbol(released_key)
                .is_some_and(|base| self.key.eq_ignore_ascii_case(base))
        {
            return true;
        }
        let lower = released_key.to_ascii_lowercase();
        (self.requires_shift && lower == "shift")
            || (self.requires_control && matches!(lower.as_str(), "control" | "ctrl"))
            || (self.requires_alt && matches!(lower.as_str(), "alt" | "option"))
            || (self.requires_platform
                && matches!(
                    lower.as_str(),
                    "platform" | "cmd" | "super" | "win" | "meta"
                ))
    }

    /// Reconciles the peek baseline against the live view after a viewport or
    /// image-view update. Returns `true` to keep peek alive (updating baseline on
    /// pure window resize/DPI change or pan), or `false` if an explicit mutation
    /// (rotate, flip, fit, scale, width-fit) invalidated the saved snapshot.
    pub(super) fn reconcile(
        &mut self,
        current: ImageView,
        orientation: OrientationTransform,
        viewport_snapshot: ([f64; 2], f64),
    ) -> bool {
        if orientation != self.orientation {
            return false;
        }
        if current.fits_width() != self.expected_fits_width {
            return false;
        }
        if viewport_snapshot != self.viewport_snapshot {
            self.viewport_snapshot = viewport_snapshot;
            self.expected_zoom = current.zoom;
            return true;
        }
        (current.zoom - self.expected_zoom).abs() <= 1e-9
    }

    pub(super) fn saved_view(self) -> ImageView {
        self.saved
    }

    #[cfg(test)]
    pub(super) fn test_stub(key: &str, saved: ImageView) -> Self {
        Self {
            key: key.to_owned(),
            requires_shift: false,
            requires_control: false,
            requires_alt: false,
            requires_platform: false,
            saved,
            orientation: OrientationTransform::IDENTITY,
            viewport_snapshot: ([800., 600.], 1.0),
            expected_zoom: saved.zoom,
            expected_fits_width: saved.fits_width(),
        }
    }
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
            let wb = self.app.set_photo_background(mode)?;
            Ok((texture, wb))
        });
        let Ok((texture, wb)) = result else {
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
        self.apply_workbench_changes(wb, None, cx);
        self.notify_ui(cx);
        true
    }

    pub(super) fn toggle_keep_photo_view(&mut self, cx: &mut Context<Self>) {
        if self.playback_view().kind() != Some(Kind::Photo) {
            return;
        }
        let next = !self.photos.keep_view;
        self.photos.keep_view = next;
        let wb = self.app.workbench_mut().set_photo_keep_view(next);
        self.apply_workbench_changes(wb, None, cx);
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

    pub(super) fn can_compare_photos(&self) -> bool {
        self.comparison_target().is_some()
    }

    fn comparison_target(&self) -> Option<StepAction> {
        if !self.photo_interactive()
            || !self.image_geometry_ready()
            || !self.photos.is_reusable()
            || self.settings().privacy_mode
        {
            return None;
        }
        self.app.photo_compare_target()
    }

    pub(super) fn toggle_photo_compare(&mut self, cx: &mut Context<Self>) {
        if self.photos.exit_compare() {
            self.photos.discard_peek();
            self.photos.cancel();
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
        let Some(reference) = self.photos.pin(self.photo_plane().map(|p| p.orientation)) else {
            self.show_toast(
                self.ui_locale().pick(
                    "此照片不支持并排比较",
                    "Comparison unavailable for this photo",
                ),
                cx,
            );
            return;
        };
        self.photos.direction = 1;
        let prev_gen = self.playback().load_generation();
        self.apply_step_action(target, true, cx);
        let next_gen = self.playback().load_generation();
        // Promote comparison only once target B actually opens on `next_gen`;
        // if the open was blocked or failed before starting, stay in single view.
        if next_gen != prev_gen && self.media_load_pending() {
            self.photos.stage_compare(next_gen, reference);
        }
    }

    pub(super) fn begin_photo_peek(
        &mut self,
        bound_key: &str,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.photos.has_peek() || !self.photo_interactive() || !self.image_geometry_ready() {
            return;
        }
        let os = cx.platform_info().os;
        let spec = if bound_key.is_empty() {
            self.keymap().effective_key("photo_peek")
        } else {
            bound_key.to_owned()
        };
        let Some(binding) = iris_core::keymap::gpui_binding(&spec)
            .and_then(|binding| Keystroke::parse_with_os(&binding, os).ok())
        else {
            return;
        };
        let previous = self.active().image;
        if previous.zoomed() {
            self.active_mut().image.reset();
            self.apply_image_change(previous, cx);
        } else {
            let position = window.mouse_position();
            let inside = self
                .active()
                .probe
                .get()
                .rect
                .is_some_and(|rect| rect.contains_point(position));
            self.toggle_image_size_at(inside.then_some(position), window, cx);
        }
        let orientation = self.photo_orientation_transform();
        let (viewport, _) = self.image_geometry();
        let scale = self.photo_backing_scale();
        self.photos.set_peek(PhotoPeek::from_keystroke(
            &binding,
            previous,
            self.active().image,
            orientation,
            (viewport, scale),
        ));
    }

    pub(super) fn end_photo_peek(&mut self, key: Option<&str>, cx: &mut Context<Self>) {
        let Some(peek) = self.photos.take_peek_if(key) else {
            return;
        };
        if self.playback_view().kind() == Some(Kind::Photo) {
            let mut saved = peek.saved_view();
            let previous = self.active().image;
            let (viewport, media) = self.image_geometry();
            saved.sync_photo_viewport(viewport, media, self.photo_backing_scale());
            self.active_mut().image = saved;
            self.apply_image_change(previous, cx);
        }
    }

    pub(super) fn reconcile_photo_peek(&mut self) {
        if !self.photos.has_peek() {
            return;
        }
        let current = self.active().image;
        let orientation = self.photo_orientation_transform();
        let (viewport, _) = self.image_geometry();
        let scale = self.photo_backing_scale();
        self.photos
            .reconcile_peek(current, orientation, (viewport, scale));
    }

    pub(super) fn view_for_photo_turn(
        &self,
        item: &iris_core::player::Prepared,
    ) -> Option<ImageView> {
        let session = self.playback_view();
        let same_album = match (session.current_media_uri(), item.target_uri()) {
            (Some(cur), Some(next)) => super::native_photo::same_photo_album(&cur, &next),
            _ => false,
        };
        let keep = (self.photos.keep_view || self.photos.comparing_or_pending())
            && !self.catalog_ui.slideshow.is_active();
        (same_album
            && keep
            && item.kind() == Some(Kind::Photo)
            && session.kind() == Some(Kind::Photo)
            && !session.is_failed())
        .then_some(self.active().image)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photo_peek_matches_shifted_symbols_and_modifier_releases() {
        let shifted = Keystroke::parse("shift-z").unwrap();
        let peek = PhotoPeek::from_keystroke(
            &shifted,
            ImageView::default(),
            ImageView::default(),
            OrientationTransform::IDENTITY,
            ([800., 600.], 1.),
        );
        assert!(peek.matches_key_up("z"));
        assert!(peek.matches_key_up("Z"));
        assert!(peek.matches_key_up("shift"));
        assert!(!peek.matches_key_up("control"));

        let bang = Keystroke::parse("!").unwrap();
        let peek_bang = PhotoPeek::from_keystroke(
            &bang,
            ImageView::default(),
            ImageView::default(),
            OrientationTransform::IDENTITY,
            ([800., 600.], 1.),
        );
        assert!(peek_bang.matches_key_up("!"));
        assert!(peek_bang.matches_key_up("1"));
        assert!(peek_bang.matches_key_up("shift"));
    }

    #[test]
    fn photo_peek_reconcile_allows_pan_and_resize_but_invalidates_mutations() {
        let mut peeking = ImageView::default();
        peeking.toggle_actual_size([800., 600.], [3200., 2400.], 1.0);
        let mut peek = PhotoPeek::from_keystroke(
            &Keystroke::parse("z").unwrap(),
            ImageView::default(),
            peeking,
            OrientationTransform::IDENTITY,
            ([800., 600.], 1.0),
        );
        // Panning keeps peek alive.
        let mut panned = peeking;
        panned.pan_by([40., -20.], [800., 600.], [3200., 2400.]);
        assert!(peek.reconcile(panned, OrientationTransform::IDENTITY, ([800., 600.], 1.0)));

        // Window resize updates zoom baseline and keeps peek alive.
        let mut resized = panned;
        resized.sync_photo_viewport([1000., 700.], [3200., 2400.], 1.0);
        assert!(peek.reconcile(
            resized,
            OrientationTransform::IDENTITY,
            ([1000., 700.], 1.0)
        ));

        // Rotation / flip invalidates peek so key-up does not clobber the rotated view.
        assert!(!peek.reconcile(
            resized,
            OrientationTransform {
                rotate_cw: 90,
                ..OrientationTransform::IDENTITY
            },
            ([1000., 700.], 1.0)
        ));

        // Explicit fit or scale change at the same viewport invalidates peek.
        assert!(!peek.reconcile(
            ImageView::default(),
            OrientationTransform::IDENTITY,
            ([1000., 700.], 1.0)
        ));

        // Switching to width-fit invalidates peek.
        let width_fit = ImageView::fit_photo_width([1000., 700.], [3200., 2400.]).unwrap();
        assert!(!peek.reconcile(
            width_fit,
            OrientationTransform::IDENTITY,
            ([1000., 700.], 1.0)
        ));
    }
}
