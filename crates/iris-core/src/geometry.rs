//! Image coordinates are physical pixels; viewport and pointer coordinates are
//! logical window units. mpv pan uses fractions of the displayed image size.

const MIN_ZOOM: f64 = -4.;
const MAX_ZOOM: f64 = 6.;
const MAX_ABS_ZOOM: f64 = 20.;
const ZOOM_EPSILON: f64 = 1e-9;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum PhotoScale {
    #[default]
    Window,
    /// Stops relative to 1:1. A resize may temporarily make this equal to fit.
    Magnification(f64),
    /// Progress through the vertically scrollable area, from top to bottom.
    /// Preserve it even when a resize temporarily fits the entire photo.
    Width(f64),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ImageView {
    /// mpv zoom is relative to the current fit, in stops.
    pub zoom: f64,
    pub pan: [f64; 2],
    photo_scale: PhotoScale,
}

impl ImageView {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn zoomed(&self) -> bool {
        self.photo_scale != PhotoScale::Window
            || (self.zoom.is_finite() && self.zoom.abs() > 0.0001)
            || (self.pan[0].is_finite() && self.pan[1].is_finite() && self.pan != [0., 0.])
    }

    fn zoom_factor(&self) -> f64 {
        if self.zoom.is_finite() {
            self.zoom.clamp(-MAX_ABS_ZOOM, MAX_ABS_ZOOM).exp2()
        } else {
            1.
        }
    }

    pub fn displayed(&self, viewport: [f64; 2], media: [f64; 2]) -> [f64; 2] {
        let scale = fit(viewport, media) * self.zoom_factor();
        if !scale.is_finite() || scale <= 0. {
            return [0., 0.];
        }
        let displayed = [media[0] * scale, media[1] * scale];
        if displayed
            .into_iter()
            .all(|value| value.is_finite() && value > 0.)
        {
            displayed
        } else {
            [0., 0.]
        }
    }

    /// Physical screen pixels per image pixel; 1.0 is actual size.
    pub fn pixel_scale(&self, viewport: [f64; 2], media: [f64; 2], backing_scale: f64) -> f64 {
        let bs = if backing_scale.is_finite() && backing_scale > 0. {
            backing_scale
        } else {
            1.
        };
        let scale = fit(viewport, media) * self.zoom_factor() * bs;
        if scale.is_finite() && scale > 0. {
            scale
        } else {
            0.
        }
    }

    pub fn is_actual_size(&self, viewport: [f64; 2], media: [f64; 2], backing_scale: f64) -> bool {
        backing_scale.is_finite()
            && backing_scale > 0.
            && Self::is_actual_scale(self.pixel_scale(viewport, media, backing_scale))
    }

    pub fn is_actual_scale(scale: f64) -> bool {
        (scale - 1.).abs() <= ZOOM_EPSILON
    }

    /// Preserve the usual zoom range, extending only the end needed to reach
    /// original pixels for tiny icons or very large panoramas.
    pub fn photo_zoom_limits(viewport: [f64; 2], media: [f64; 2], backing_scale: f64) -> [f64; 2] {
        zoom_limits(actual_zoom(viewport, media, backing_scale).unwrap_or_default())
    }

    pub fn fits_width(&self) -> bool {
        matches!(self.photo_scale, PhotoScale::Width(_))
    }

    /// Width is a logical viewport constraint, independent of display scale.
    /// Start at the first row, or center vertically if the image already fits.
    pub fn fit_photo_width(viewport: [f64; 2], media: [f64; 2]) -> Option<Self> {
        Self::width_view(viewport, media, 0., 0.)
    }

    fn width_view(viewport: [f64; 2], media: [f64; 2], mut progress: f64, dy: f64) -> Option<Self> {
        let fitted = fit(viewport, media);
        // Tall strips can legitimately exceed the normal +6 stop zoom limit.
        // Still respect the absolute transform range shared with mpv.
        let zoom = (viewport[0] / media[0] / fitted).log2();
        if fitted <= 0. || !(0.0..=MAX_ABS_ZOOM).contains(&zoom) {
            return None;
        }
        let height = media[1] * (fitted * zoom.exp2());
        if !height.is_finite() || height <= 0. {
            return None;
        }
        let span = (height - viewport[1]).max(0.);
        if span > 0. {
            progress = (progress - dy / span).clamp(0., 1.);
        }
        Some(Self {
            zoom,
            pan: [0., (0.5 - progress) * span / height],
            photo_scale: PhotoScale::Width(progress),
        })
    }

    /// Exact magnification selected in the photo menu, preserving the image
    /// point at the viewport center. Never offer a scale that would be clipped.
    pub fn with_photo_scale(
        mut self,
        scale: f64,
        viewport: [f64; 2],
        media: [f64; 2],
        backing_scale: f64,
    ) -> Option<Self> {
        let actual = actual_zoom(viewport, media, backing_scale)?;
        let [min, max] = zoom_limits(actual);
        let magnification = scale.log2();
        let zoom = actual + magnification;
        if !(min..=max).contains(&zoom) {
            return None;
        }
        self.sanitize();
        self.zoom = zoom;
        self.photo_scale = PhotoScale::Magnification(magnification);
        self.clamp(viewport, media);
        Some(self)
    }

    /// Keeps the media point beneath the pointer fixed while changing scale.
    pub fn zoom_at(&mut self, delta: f64, pointer: [f64; 2], viewport: [f64; 2], media: [f64; 2]) {
        if !delta.is_finite() || !finite_point(pointer) || fit(viewport, media) <= 0. {
            return;
        }
        self.sanitize();
        let zoom = (self.zoom + delta).clamp(MIN_ZOOM, MAX_ZOOM);
        self.zoom_to(zoom, pointer, viewport, media);
        self.photo_scale = PhotoScale::Window;
    }

    pub fn zoom_photo_at(
        &mut self,
        delta: f64,
        pointer: [f64; 2],
        viewport: [f64; 2],
        media: [f64; 2],
        backing_scale: f64,
    ) {
        let Some(actual) = actual_zoom(viewport, media, backing_scale) else {
            return;
        };
        if !delta.is_finite() || !finite_point(pointer) {
            return;
        }
        self.sanitize();
        self.reframe_photo(viewport, media, actual);
        let [min, max] = zoom_limits(actual);
        if self.zoom >= max && delta >= 0. {
            return;
        }
        let zoom = (self.zoom + delta).clamp(min, max);
        if zoom == self.zoom {
            return;
        }
        if zoom.abs() <= ZOOM_EPSILON {
            self.reset();
            return;
        }
        self.zoom_to(zoom, pointer, viewport, media);
        self.photo_scale = PhotoScale::Magnification(zoom - actual);
    }

    fn zoom_to(&mut self, zoom: f64, pointer: [f64; 2], viewport: [f64; 2], media: [f64; 2]) {
        if zoom == self.zoom {
            return;
        }
        let old = self.displayed(viewport, media);
        let factor = (zoom - self.zoom).exp2();
        for axis in 0..2 {
            let anchor = pointer[axis] - viewport[axis] * 0.5;
            let old_offset = self.pan[axis] * old[axis];
            self.pan[axis] =
                (anchor - (anchor - old_offset) * factor) / (old[axis] * factor).max(1.);
        }
        self.zoom = zoom;
        self.clamp(viewport, media);
    }

    pub fn pan_by(&mut self, delta: [f64; 2], viewport: [f64; 2], media: [f64; 2]) {
        if !finite_point(delta) || fit(viewport, media) <= 0. {
            return;
        }
        self.sanitize();
        if let PhotoScale::Width(progress) = self.photo_scale {
            if let Some(view) = Self::width_view(viewport, media, progress, delta[1]) {
                *self = view;
            }
            return;
        }
        let displayed = self.displayed(viewport, media);
        for axis in 0..2 {
            self.pan[axis] += delta[axis] / displayed[axis].max(1.);
        }
        self.clamp(viewport, media);
    }

    pub fn flip_pan(&mut self, axis: usize) {
        if axis >= self.pan.len() {
            return;
        }
        self.pan[axis] *= -1.;
        if axis == 1
            && let PhotoScale::Width(progress) = &mut self.photo_scale
        {
            *progress = 1. - *progress;
        }
    }

    pub fn toggle_actual_size(&mut self, viewport: [f64; 2], media: [f64; 2], backing_scale: f64) {
        self.toggle_actual_size_at(None, viewport, media, backing_scale);
    }

    /// Keyboard actions center the photo. A double-click keeps the selected
    /// source point under the cursor wherever the image bounds allow it.
    pub fn toggle_actual_size_at(
        &mut self,
        pointer: Option<[f64; 2]>,
        viewport: [f64; 2],
        media: [f64; 2],
        backing_scale: f64,
    ) {
        let Some(actual) = actual_zoom(viewport, media, backing_scale) else {
            return;
        };
        if pointer.is_some_and(|p| !finite_point(p)) {
            return;
        }
        self.sanitize();
        self.reframe_photo(viewport, media, actual);
        if self.photo_scale == PhotoScale::Magnification(0.)
            || (self.zoomed()
                && !self.fits_width()
                && self.is_actual_size(viewport, media, backing_scale))
        {
            self.reset();
            return;
        }
        let zoom = actual.clamp(-MAX_ABS_ZOOM, MAX_ABS_ZOOM);
        if let Some(point) = pointer {
            self.zoom_to(zoom, point, viewport, media);
        } else {
            self.zoom = zoom;
            self.pan = [0., 0.];
        }
        self.photo_scale = PhotoScale::Magnification(0.);
    }

    /// A pan fraction already identifies the same center in source space.
    /// Only constrain it when the new viewport exposes an image edge.
    pub fn sync_photo_viewport(&mut self, viewport: [f64; 2], media: [f64; 2], backing_scale: f64) {
        if let Some(actual) = actual_zoom(viewport, media, backing_scale) {
            self.reframe_photo(viewport, media, actual);
        }
    }

    fn reframe_photo(&mut self, viewport: [f64; 2], media: [f64; 2], actual: f64) {
        let magnification = match self.photo_scale {
            PhotoScale::Window => return,
            PhotoScale::Width(progress) => {
                if let Some(view) = Self::width_view(viewport, media, progress, 0.) {
                    *self = view;
                }
                return;
            }
            PhotoScale::Magnification(magnification) => magnification,
        };
        let [min, max] = zoom_limits(actual);
        let zoom = (magnification + actual).clamp(min, max);
        if (zoom - self.zoom).abs() > ZOOM_EPSILON {
            self.zoom = zoom;
        }
        self.clamp(viewport, media);
    }

    fn sanitize(&mut self) {
        if !self.zoom.is_finite() || !finite_point(self.pan) {
            self.reset();
        }
    }

    fn clamp(&mut self, viewport: [f64; 2], media: [f64; 2]) {
        let displayed = self.displayed(viewport, media);
        for axis in 0..2 {
            let limit =
                ((displayed[axis] - viewport[axis]) / (2. * displayed[axis].max(1.))).max(0.);
            self.pan[axis] = self.pan[axis].clamp(-limit, limit);
        }
    }
}

fn zoom_limits(actual: f64) -> [f64; 2] {
    let target = actual.clamp(-MAX_ABS_ZOOM, MAX_ABS_ZOOM);
    [MIN_ZOOM.min(target), MAX_ZOOM.max(target)]
}

fn finite_point([x, y]: [f64; 2]) -> bool {
    x.is_finite() && y.is_finite()
}

/// The scale at which mpv shows the whole image in the viewport.
fn fit(viewport: [f64; 2], media: [f64; 2]) -> f64 {
    if !viewport
        .into_iter()
        .chain(media)
        .all(|v| v.is_finite() && v > 0.)
    {
        return 0.;
    }
    let scale = (viewport[0] / media[0]).min(viewport[1] / media[1]);
    if scale.is_finite() && scale > 0. {
        scale
    } else {
        0.
    }
}

fn actual_zoom(viewport: [f64; 2], media: [f64; 2], backing_scale: f64) -> Option<f64> {
    let scale = fit(viewport, media) * backing_scale;
    (scale.is_finite() && scale > 0.).then(|| -scale.log2())
}

/// Canonical 90°-step image orientation: source-space mirror (`hflip` / `vflip`)
/// followed by clockwise rotation (`0 | 90 | 180 | 270`).
///
/// [`Self::normalized`] canonicalizes every member of the 8-element dihedral group
/// into `vflip == false`, `hflip: bool`, and `rotate_cw ∈ {0, 90, 180, 270}` (using
/// the identity `vflip + R(θ) == hflip + R((θ + 180) mod 360)`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OrientationTransform {
    pub rotate_cw: u16,
    pub hflip: bool,
    pub vflip: bool,
}

impl OrientationTransform {
    pub const IDENTITY: Self = Self {
        rotate_cw: 0,
        hflip: false,
        vflip: false,
    };

    const fn snap_quarter_turn(deg: u16) -> u16 {
        ((deg % 360) / 90 * 90) % 360
    }

    pub const fn normalized(self) -> Self {
        let mut rot = ((self.rotate_cw % 360) / 90 * 90) % 360;
        let mut hflip = self.hflip;
        if self.vflip {
            hflip = !hflip;
            rot = (rot + 180) % 360;
        }
        Self {
            rotate_cw: rot,
            hflip,
            vflip: false,
        }
    }

    /// Converts an EXIF orientation tag (`1..=8`) into a normalized [`OrientationTransform`].
    pub const fn from_exif_orientation(exif: u16) -> Self {
        let raw = match exif {
            2 => Self {
                rotate_cw: 0,
                hflip: true,
                vflip: false,
            },
            3 => Self {
                rotate_cw: 180,
                hflip: false,
                vflip: false,
            },
            4 => Self {
                rotate_cw: 0,
                hflip: false,
                vflip: true,
            },
            5 => Self {
                rotate_cw: 90,
                hflip: false,
                vflip: true,
            },
            6 => Self {
                rotate_cw: 90,
                hflip: false,
                vflip: false,
            },
            7 => Self {
                rotate_cw: 270,
                hflip: false,
                vflip: true,
            },
            8 => Self {
                rotate_cw: 270,
                hflip: false,
                vflip: false,
            },
            _ => Self::IDENTITY,
        };
        raw.normalized()
    }

    /// Converts this transform back to its equivalent EXIF orientation tag (`1..=8`).
    pub const fn to_exif_orientation(self) -> u16 {
        let norm = self.normalized();
        match (norm.hflip, norm.rotate_cw) {
            (false, 90) => 6,
            (false, 180) => 3,
            (false, 270) => 8,
            (true, 0) => 2,
            (true, 90) => 7,
            (true, 180) => 4,
            (true, 270) => 5,
            _ => 1,
        }
    }

    /// Composes source-space user flips and extra clockwise rotation matching `Photo` filter order.
    pub const fn with_user_transforms(
        self,
        extra_rotate_cw: u16,
        extra_hflip: bool,
        extra_vflip: bool,
    ) -> Self {
        let extra = Self::snap_quarter_turn(extra_rotate_cw);
        Self {
            rotate_cw: (Self::snap_quarter_turn(self.rotate_cw) + extra) % 360,
            hflip: self.hflip ^ extra_hflip,
            vflip: self.vflip ^ extra_vflip,
        }
        .normalized()
    }

    pub const fn is_axis_swapped(self) -> bool {
        matches!(Self::snap_quarter_turn(self.rotate_cw), 90 | 270)
    }

    pub const fn transformed_dimensions(self, width: u32, height: u32) -> (u32, u32) {
        if self.is_axis_swapped() {
            (height, width)
        } else {
            (width, height)
        }
    }

    /// Maps normalized unrotated source coordinates `[u, v]` in `[0, 1]` into oriented display coordinates `[x, y]`.
    pub fn map_source_norm(self, u: f64, v: f64) -> [f64; 2] {
        let u1 = if self.hflip { 1.0 - u } else { u };
        let v1 = if self.vflip { 1.0 - v } else { v };
        match Self::snap_quarter_turn(self.rotate_cw) {
            90 => [1.0 - v1, u1],
            180 => [1.0 - u1, 1.0 - v1],
            270 => [v1, 1.0 - u1],
            _ => [u1, v1],
        }
    }

    /// Exact inverse of [`Self::map_source_norm`], mapping oriented display `[x, y]` back to unrotated source `[u, v]`.
    pub fn unmap_oriented_norm(self, x: f64, y: f64) -> [f64; 2] {
        let [u1, v1] = match Self::snap_quarter_turn(self.rotate_cw) {
            90 => [y, 1.0 - x],
            180 => [1.0 - x, 1.0 - y],
            270 => [1.0 - y, x],
            _ => [x, y],
        };
        let u = if self.hflip { 1.0 - u1 } else { u1 };
        let v = if self.vflip { 1.0 - v1 } else { v1 };
        [u, v]
    }
}

/// Axis-aligned rectangle in `f64` logical viewport or physical source pixel coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RectF64 {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl RectF64 {
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        w: 0.0,
        h: 0.0,
    };

    pub fn is_empty(&self) -> bool {
        !self.x.is_finite()
            || !self.y.is_finite()
            || !self.w.is_finite()
            || !self.h.is_finite()
            || self.w <= 0.0
            || self.h <= 0.0
    }

    pub fn intersect(&self, other: Self) -> Self {
        if self.is_empty() || other.is_empty() {
            return Self::ZERO;
        }
        let self_x1 = self.x + self.w;
        if !self_x1.is_finite() {
            return Self::ZERO;
        }
        let self_y1 = self.y + self.h;
        if !self_y1.is_finite() {
            return Self::ZERO;
        }
        let other_x1 = other.x + other.w;
        if !other_x1.is_finite() {
            return Self::ZERO;
        }
        let other_y1 = other.y + other.h;
        if !other_y1.is_finite() {
            return Self::ZERO;
        }
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self_x1.min(other_x1);
        let y1 = self_y1.min(other_y1);
        if x1 <= x0 || y1 <= y0 {
            Self::ZERO
        } else {
            Self {
                x: x0,
                y: y0,
                w: x1 - x0,
                h: y1 - y0,
            }
        }
    }
}

/// Pure viewport-to-source affine geometry combining [`ImageView`] zoom/pan with [`OrientationTransform`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PhotoViewportTransform {
    pub view: ImageView,
    pub orientation: OrientationTransform,
}

impl PhotoViewportTransform {
    pub const fn new(view: ImageView, orientation: OrientationTransform) -> Self {
        Self {
            view,
            orientation: orientation.normalized(),
        }
    }

    fn oriented_media(
        source_size: [f64; 2],
        orientation: OrientationTransform,
    ) -> Option<[f64; 2]> {
        if !source_size[0].is_finite()
            || !source_size[1].is_finite()
            || source_size[0] <= 0.0
            || source_size[1] <= 0.0
        {
            return None;
        }
        Some(if orientation.is_axis_swapped() {
            [source_size[1], source_size[0]]
        } else {
            source_size
        })
    }

    /// Logical-units-per-source-pixel scale at fit-to-viewport (`zoom == 0`).
    pub fn fit_scale_oriented(
        viewport: [f64; 2],
        source_size: [f64; 2],
        orientation: OrientationTransform,
    ) -> f64 {
        let Some(media) = Self::oriented_media(source_size, orientation) else {
            return 0.0;
        };
        fit(viewport, media)
    }

    /// Computes the displayed oriented photo rectangle in logical viewport coordinates.
    pub fn source_to_viewport_rect(&self, viewport: [f64; 2], source_size: [f64; 2]) -> RectF64 {
        let Some(media) = Self::oriented_media(source_size, self.orientation) else {
            return RectF64::ZERO;
        };
        let displayed = self.view.displayed(viewport, media);
        if displayed[0] <= 0.0 || displayed[1] <= 0.0 {
            return RectF64::ZERO;
        }
        let pan_x = if self.view.pan[0].is_finite() {
            self.view.pan[0]
        } else {
            0.0
        };
        let pan_y = if self.view.pan[1].is_finite() {
            self.view.pan[1]
        } else {
            0.0
        };
        let rect = RectF64 {
            x: viewport[0] * 0.5 + pan_x * displayed[0] - displayed[0] * 0.5,
            y: viewport[1] * 0.5 + pan_y * displayed[1] - displayed[1] * 0.5,
            w: displayed[0],
            h: displayed[1],
        };
        if rect.is_empty() { RectF64::ZERO } else { rect }
    }

    /// Maps a logical viewport coordinate back to unrotated source pixel coordinates `[sx, sy]`.
    pub fn viewport_to_source_point(
        &self,
        viewport: [f64; 2],
        source_size: [f64; 2],
        point: [f64; 2],
    ) -> Option<[f64; 2]> {
        if !point[0].is_finite() || !point[1].is_finite() {
            return None;
        }
        let rect = self.source_to_viewport_rect(viewport, source_size);
        if rect.is_empty() {
            return None;
        }
        let ox = (point[0] - rect.x) / rect.w;
        let oy = (point[1] - rect.y) / rect.h;
        let [u, v] = self.orientation.unmap_oriented_norm(ox, oy);
        let source_point = [u * source_size[0], v * source_size[1]];
        source_point
            .into_iter()
            .all(|value| value.is_finite())
            .then_some(source_point)
    }

    /// Computes the visible sub-rectangle in unrotated source pixel coordinates `[0..src_w, 0..src_h]`.
    pub fn visible_source_crop(&self, viewport: [f64; 2], source_size: [f64; 2]) -> RectF64 {
        let img_rect = self.source_to_viewport_rect(viewport, source_size);
        if img_rect.is_empty() {
            return RectF64::ZERO;
        }
        let vp_rect = RectF64 {
            x: 0.0,
            y: 0.0,
            w: viewport[0],
            h: viewport[1],
        };
        let vis = img_rect.intersect(vp_rect);
        if vis.is_empty() {
            return RectF64::ZERO;
        }
        let ox0 = ((vis.x - img_rect.x) / img_rect.w).clamp(0.0, 1.0);
        let oy0 = ((vis.y - img_rect.y) / img_rect.h).clamp(0.0, 1.0);
        let ox1 = ((vis.x + vis.w - img_rect.x) / img_rect.w).clamp(0.0, 1.0);
        let oy1 = ((vis.y + vis.h - img_rect.y) / img_rect.h).clamp(0.0, 1.0);
        let corners = [
            self.orientation.unmap_oriented_norm(ox0, oy0),
            self.orientation.unmap_oriented_norm(ox1, oy0),
            self.orientation.unmap_oriented_norm(ox1, oy1),
            self.orientation.unmap_oriented_norm(ox0, oy1),
        ];
        let mut min_u = 1.0_f64;
        let mut max_u = 0.0_f64;
        let mut min_v = 1.0_f64;
        let mut max_v = 0.0_f64;
        for [u, v] in corners {
            min_u = min_u.min(u.clamp(0.0, 1.0));
            max_u = max_u.max(u.clamp(0.0, 1.0));
            min_v = min_v.min(v.clamp(0.0, 1.0));
            max_v = max_v.max(v.clamp(0.0, 1.0));
        }
        if max_u <= min_u || max_v <= min_v {
            RectF64::ZERO
        } else {
            let crop = RectF64 {
                x: min_u * source_size[0],
                y: min_v * source_size[1],
                w: (max_u - min_u) * source_size[0],
                h: (max_v - min_v) * source_size[1],
            };
            if crop.is_empty() { RectF64::ZERO } else { crop }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photo_width_starts_at_the_first_row_and_reaches_both_edges_without_horizontal_drift() {
        let (vp, media) = ([400., 320.], [800., 6400.]);
        let visible = |view| {
            PhotoViewportTransform::new(view, OrientationTransform::IDENTITY)
                .visible_source_crop(vp, media)
        };
        let mut view = ImageView::fit_photo_width(vp, media).unwrap();
        assert!(view.zoomed() && view.fits_width());
        for (dy, top) in [
            (0., 0.),
            (-80., 160.),
            (-1e6, 5760.),
            (-5., 5760.),
            (1e6, 0.),
        ] {
            view.pan_by([100., dy], vp, media);
            let crop = visible(view);
            assert!(crop.x.abs() < 1e-8 && (crop.w - media[0]).abs() < 1e-8);
            assert!((crop.y - top).abs() < 1e-8 && (crop.h - 640.).abs() < 1e-8);
        }
        view.flip_pan(1);
        view.sync_photo_viewport(vp, media, 2.);
        assert!((visible(view).y - 5760.).abs() < 1e-8);
        view.flip_pan(0);
        assert!((visible(view).y - 5760.).abs() < 1e-8);
    }

    #[test]
    fn photo_width_tracks_reading_progress_through_narrow_resizes_and_dpi_changes() {
        let media = [2000., 8000.];
        let mut view = ImageView::fit_photo_width([500., 400.], media).unwrap();
        view.pan_by([0., -400.], [500., 400.], media); // One quarter through.
        for (vp, dpi, y) in [
            ([320., 320.], 1.5, -240.),
            ([100., 1200.], 2., 400.), // Fits without scrolling, center vertically.
            ([700., 300.], 1., -625.),
            ([500., 400.], 2., -400.),
        ] {
            view.sync_photo_viewport(vp, media, dpi);
            let rect = PhotoViewportTransform::new(view, OrientationTransform::IDENTITY)
                .source_to_viewport_rect(vp, media);
            assert!((rect.y - y).abs() < 1e-8 && (rect.w - vp[0]).abs() < 1e-8);
            assert!((view.pixel_scale(vp, media, dpi) - vp[0] / media[0] * dpi).abs() < 1e-8);
            let settled = view;
            view.sync_photo_viewport(vp, media, dpi);
            view.sync_photo_viewport([0., 0.], media, dpi);
            assert_eq!(view, settled);
        }
    }

    #[test]
    fn photo_width_honors_rotated_axes_and_yields_to_explicit_zoom_and_reset() {
        let (vp, source) = ([500., 400.], [4000., 500.]);
        let landscape = ImageView::fit_photo_width(vp, source).unwrap();
        assert!(landscape.fits_width() && landscape.zoomed());
        assert_eq!(landscape.zoom, 0.);
        let portrait = [source[1], source[0]];
        let mut view = ImageView::fit_photo_width(vp, portrait).unwrap();
        let rotated =
            PhotoViewportTransform::new(view, OrientationTransform::from_exif_orientation(6))
                .source_to_viewport_rect(vp, source);
        assert!(rotated.y.abs() < 1e-8 && (rotated.w - vp[0]).abs() < 1e-8);
        assert!(view.is_actual_size(vp, portrait, 1.));
        view.toggle_actual_size(vp, portrait, 1.);
        assert!(view.zoomed() && !view.fits_width());
        assert_eq!(view.pan, [0., 0.]);
        view.toggle_actual_size(vp, portrait, 1.);
        assert_eq!(view, ImageView::default());
        let mut view = ImageView::fit_photo_width(vp, portrait).unwrap();
        assert!(
            !view
                .with_photo_scale(0.5, vp, portrait, 1.)
                .unwrap()
                .fits_width()
        );
        view.zoom_photo_at(0.25, [20., 50.], vp, portrait, 1.);
        assert!(view.zoomed() && !view.fits_width());
        view.reset();
        assert_eq!(view, ImageView::default());
    }

    #[test]
    fn flip_pan_ignores_invalid_axis_without_panicking() {
        let mut view = ImageView {
            pan: [0.25, -0.5],
            ..ImageView::default()
        };
        view.flip_pan(2);
        assert_eq!(view.pan, [0.25, -0.5]);
    }

    #[test]
    fn photo_width_exceeds_ordinary_zoom_for_long_strips_but_never_emits_invalid_geometry() {
        let (vp, media) = ([800., 600.], [32., 16384.]);
        let mut view = ImageView::fit_photo_width(vp, media).unwrap();
        let top = view;
        assert!(view.zoom > MAX_ZOOM);
        view.zoom_photo_at(0.25, [400., 300.], vp, media, 2.);
        assert_eq!(view, top);
        view.pan_by([0., -f64::MAX], vp, media);
        let rect = PhotoViewportTransform::new(view, OrientationTransform::IDENTITY)
            .source_to_viewport_rect(vp, media);
        assert!((rect.w - vp[0]).abs() < 1e-8 && (rect.y + rect.h - vp[1]).abs() < 1e-8);
        for bad in [[0., 1.], [1., f64::NAN], [f64::INFINITY, 1.], [-1., 1.]] {
            assert!(ImageView::fit_photo_width(vp, bad).is_none());
            assert!(ImageView::fit_photo_width(bad, media).is_none());
        }
    }

    #[test]
    fn explicit_photo_scale_locks_even_at_fit_and_preserves_the_center_when_possible() {
        let vp = [800., 600.];
        let media = [3200., 2400.];
        let mut view = ImageView::default()
            .with_photo_scale(0.5, vp, media, 2.)
            .unwrap();
        assert!(view.zoomed());
        assert_eq!(view.zoom, 0.);
        view.sync_photo_viewport([400., 300.], media, 2.);
        assert_eq!(view.pixel_scale([400., 300.], media, 2.), 0.5);
        view.pan_by([48., -32.], [400., 300.], media);
        let closer = view.with_photo_scale(2., vp, media, 2.).unwrap();
        assert_eq!(closer.pan, view.pan);
        assert_eq!(closer.pixel_scale(vp, media, 2.), 2.);
        for invalid in [0., -1., f64::NAN, f64::INFINITY, 1000.] {
            assert!(view.with_photo_scale(invalid, vp, media, 2.).is_none());
        }
        assert!(view.with_photo_scale(0.5, vp, [16., 16.], 2.).is_none());
        assert!(view.with_photo_scale(1., vp, [16., 16.], 2.).is_some());
    }

    #[test]
    fn pixel_scale_reads_one_at_actual_size() {
        let mut view = ImageView::default();
        let (viewport, media) = ([800., 600.], [3200., 2400.]);
        assert!((view.pixel_scale(viewport, media, 2.) - 0.5).abs() < 1e-9);
        view.toggle_actual_size(viewport, media, 2.);
        assert!((view.pixel_scale(viewport, media, 2.) - 1.).abs() < 1e-9);
    }

    #[test]
    fn toggle_actual_size_jumps_to_one_to_one_from_other_zooms_before_fitting() {
        let mut view = ImageView::default();
        let (viewport, media, bs) = ([800., 600.], [3200., 2400.], 2.);

        // Zoom to 200% (`pixel_scale == 2.0`), then toggle actual size -> 100% (1:1), not Fit.
        view.zoom_at(2.0, [400., 300.], viewport, media);
        assert!((view.pixel_scale(viewport, media, bs) - 2.0).abs() < 1e-9);
        view.toggle_actual_size(viewport, media, bs);
        assert!((view.pixel_scale(viewport, media, bs) - 1.0).abs() < 1e-9);
        assert_eq!(view.pan, [0., 0.]);

        // Toggling again while already at ~100% resets back to Fit (`zoom == 0.0`).
        view.toggle_actual_size(viewport, media, bs);
        assert_eq!(view.zoom, 0.0);
        assert_eq!(view.pan, [0., 0.]);

        // Zoomed out to 25% -> toggles to 100% first.
        view.zoom_at(-1.0, [400., 300.], viewport, media);
        assert!((view.pixel_scale(viewport, media, bs) - 0.25).abs() < 1e-9);
        view.toggle_actual_size(viewport, media, bs);
        assert!((view.pixel_scale(viewport, media, bs) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn near_actual_fit_can_toggle_to_exact_pixels_in_both_directions() {
        let viewport = [800., 600.];
        for media in [[808., 606.], [792., 594.]] {
            let mut view = ImageView::default();
            assert!(!view.is_actual_size(viewport, media, 1.));
            view.toggle_actual_size(viewport, media, 1.);
            assert!(view.is_actual_size(viewport, media, 1.));
            assert!((view.pixel_scale(viewport, media, 1.) - 1.).abs() < 1e-12);
            view.toggle_actual_size(viewport, media, 1.);
            assert_eq!(view, ImageView::default());
        }
    }

    #[test]
    fn actual_size_and_zoom_steps_reach_icons_and_panoramas_without_changing_video_limits() {
        let vp = [800., 600.];
        for (media, dpi, step, edge) in [([32., 32.], 2., -100., 0), ([4000., 40000.], 1., 100., 1)]
        {
            let mut view = ImageView::default();
            let limits = ImageView::photo_zoom_limits(vp, media, dpi);
            view.toggle_actual_size(vp, media, dpi);
            assert_eq!(view.zoom, limits[edge]);
            assert!((view.pixel_scale(vp, media, dpi) - 1.).abs() < 1e-12);
            view.reset();
            let pointer = [600., 480.];
            view.zoom_photo_at(step, pointer, vp, media, dpi);
            assert_eq!(view.zoom, limits[edge]);
            assert!(view.is_actual_size(vp, media, dpi));
            let at_limit = view;
            view.zoom_photo_at(step, [0., 0.], vp, media, dpi);
            assert_eq!(view, at_limit);
            view.zoom_photo_at(-step.signum() * 0.25, pointer, vp, media, dpi);
            assert!(((view.zoom - at_limit.zoom).abs() - 0.25).abs() < 1e-9);

            let mut video = ImageView::default();
            video.zoom_at(step, pointer, vp, media);
            assert_eq!(video.zoom, [-4., 6.][edge]);
        }
    }

    #[test]
    fn double_click_anchors_the_same_source_pixel_from_a_panned_partial_zoom() {
        let (vp, source, pointer) = ([800., 600.], [3600., 4800.], [550., 375.]);
        let rotation = OrientationTransform::from_exif_orientation(6);
        let media = [source[1], source[0]];
        let mut view = ImageView::default();
        view.zoom_photo_at(1., [400., 300.], vp, media, 1.5);
        view.pan_by([60., -30.], vp, media);
        let source_at_cursor = |v| {
            PhotoViewportTransform::new(v, rotation)
                .viewport_to_source_point(vp, source, pointer)
                .unwrap()
        };
        let before = source_at_cursor(view);
        view.toggle_actual_size_at(Some(pointer), vp, media, 1.5);
        assert!(view.is_actual_size(vp, media, 1.5));
        let after = source_at_cursor(view);
        for axis in 0..2 {
            assert!((before[axis] - after[axis]).abs() < 1e-9);
        }
        view.toggle_actual_size_at(Some(pointer), vp, media, 1.5);
        assert_eq!(view, ImageView::default());
    }

    #[test]
    fn photo_reframes_preserve_scale_and_center_until_the_edge_then_reset_for_new_media() {
        let (vp, media) = ([800., 600.], [3200., 2400.]);
        let mut view = ImageView::default();
        view.zoom_photo_at(1.25, [400., 300.], vp, media, 2.);
        view.pan_by([125., -75.], vp, media);
        let scale = view.pixel_scale(vp, media, 2.);
        let pan = view.pan;
        for (new_vp, dpi) in [([570., 600.], 2.), ([1100., 750.], 1.5), (vp, 1.)] {
            view.sync_photo_viewport(new_vp, media, dpi);
            assert!((view.pixel_scale(new_vp, media, dpi) - scale).abs() < 1e-12);
            assert_eq!(view.pan, pan);
            let settled = view;
            view.sync_photo_viewport(new_vp, media, dpi);
            assert_eq!(view, settled);
        }
        view.sync_photo_viewport([2400., 1800.], media, 2.);
        assert_eq!(view.pan, [0., 0.]);
        view.reset();
        view.sync_photo_viewport(vp, [2400., 3200.], 2.);
        assert_eq!(view, ImageView::default());
    }

    #[test]
    fn reaching_a_zoom_limit_on_resize_does_not_lose_the_requested_magnification() {
        let (vp, media) = ([1200., 900.], [4800., 3600.]);
        let mut view = ImageView::default();
        view.zoom_photo_at(6., [600., 450.], vp, media, 2.);
        let requested = view.pixel_scale(vp, media, 2.);
        let small = [600., 450.];
        view.sync_photo_viewport(small, media, 2.);
        assert_eq!(view.zoom, MAX_ZOOM);
        assert!(view.pixel_scale(small, media, 2.) < requested);
        view.sync_photo_viewport(vp, media, 2.);
        assert_eq!(view.pixel_scale(vp, media, 2.), requested);
    }

    #[test]
    fn actual_size_survives_crossing_fit_and_invalid_layout_until_explicit_reset() {
        let mut view = ImageView::default();
        let media = [1600., 1200.];
        let vp = [800., 600.];
        view.toggle_actual_size(vp, media, 2.);
        assert_eq!(view.zoom, 0.);
        assert!(view.zoomed());
        for bad_vp in [[0., 0.], [f64::NAN, 600.]] {
            let previous = view;
            view.sync_photo_viewport(bad_vp, media, 1.);
            view.toggle_actual_size(bad_vp, media, 1.);
            assert_eq!(view, previous);
        }
        view.sync_photo_viewport(vp, media, 1.);
        assert_eq!(view.zoom, 1.);
        view.sync_photo_viewport(vp, media, 2.);
        assert_eq!(view.zoom, 0.);
        view.sync_photo_viewport([1200., 900.], media, 2.);
        assert!(view.is_actual_size([1200., 900.], media, 2.));
        view.toggle_actual_size([1200., 900.], media, 2.);
        view.sync_photo_viewport(vp, media, 1.);
        assert_eq!(view, ImageView::default());
    }

    #[test]
    fn zoom_preserves_pointer_media_coordinate() {
        let mut view = ImageView::default();
        let viewport = [800., 600.];
        let media = [1600., 1200.];
        let pointer = [500., 360.];
        let before = view.displayed(viewport, media);
        let point = [
            (pointer[0] - 400.) / before[0],
            (pointer[1] - 300.) / before[1],
        ];
        view.zoom_at(1., pointer, viewport, media);
        let after = view.displayed(viewport, media);
        assert!(((pointer[0] - 400.) / after[0] - view.pan[0] - point[0]).abs() < 1e-9);
        assert!(((pointer[1] - 300.) / after[1] - view.pan[1] - point[1]).abs() < 1e-9);
    }

    #[test]
    fn pan_cannot_lose_image_and_reset_restores_fit() {
        let mut view = ImageView::default();
        view.pan_by([10000., -10000.], [800., 600.], [1600., 1200.]);
        assert_eq!(view.pan, [0., 0.]);
        view.zoom_at(1., [400., 300.], [800., 600.], [1600., 1200.]);
        view.pan_by([10000., -10000.], [800., 600.], [1600., 1200.]);
        assert_eq!(view.pan, [0.25, -0.25]);
        view.reset();
        assert_eq!(view.displayed([800., 600.], [1600., 1200.]), [800., 600.]);
    }

    #[test]
    fn orientation_exif_roundtrip_and_forward_inverse_bijection() {
        for exif in 1..=8 {
            let base = OrientationTransform::from_exif_orientation(exif);
            assert_eq!(base.to_exif_orientation(), exif, "exif={exif}");
            assert!(!base.vflip, "canonical form clears vflip for exif={exif}");
            for rot in [0, 90, 180, 270] {
                for hflip in [false, true] {
                    for vflip in [false, true] {
                        let composed = base.with_user_transforms(rot, hflip, vflip);
                        assert!(
                            (1..=8).contains(&composed.to_exif_orientation()),
                            "exif={exif} rot={rot} h={hflip} v={vflip}"
                        );
                        for (u, v) in [(0.0, 0.0), (1.0, 0.0), (0.25, 0.75), (0.8, 0.1)] {
                            let [x, y] = composed.map_source_norm(u, v);
                            let [ru, rv] = composed.unmap_oriented_norm(x, y);
                            assert!((ru - u).abs() < 1e-12 && (rv - v).abs() < 1e-12);
                        }
                    }
                }
            }
        }
        assert_eq!(
            OrientationTransform::from_exif_orientation(6).transformed_dimensions(4000, 3000),
            (3000, 4000)
        );
        assert_eq!(
            OrientationTransform::from_exif_orientation(3).transformed_dimensions(4000, 3000),
            (4000, 3000)
        );
    }

    #[test]
    fn photo_viewport_transform_crops_and_rejects_degenerate_bounds() {
        let vp = [1000.0, 1000.0];
        let src = [4000.0, 2000.0];
        // EXIF 6 (90° CW): oriented media is 2000×4000; fit scale in 1000×1000 is 0.25 -> 500×1000 centered at x=250.
        let orient = OrientationTransform::from_exif_orientation(6);
        assert!((PhotoViewportTransform::fit_scale_oriented(vp, src, orient) - 0.25).abs() < 1e-9);
        let mut xform = PhotoViewportTransform::new(ImageView::default(), orient);
        let rect = xform.source_to_viewport_rect(vp, src);
        assert!((rect.x - 250.0).abs() < 1e-9 && rect.y.abs() < 1e-9);
        assert!((rect.w - 500.0).abs() < 1e-9 && (rect.h - 1000.0).abs() < 1e-9);

        // At fit zoom, the entire unrotated source is visible.
        let full_crop = xform.visible_source_crop(vp, src);
        assert!(full_crop.x.abs() < 1e-9 && full_crop.y.abs() < 1e-9);
        assert!((full_crop.w - 4000.0).abs() < 1e-9 && (full_crop.h - 2000.0).abs() < 1e-9);

        // Top-right of oriented display (x=750, y=0) corresponds to unrotated top-left (0, 0) under 90° CW.
        let tl_src = xform
            .viewport_to_source_point(vp, src, [750.0, 0.0])
            .unwrap();
        assert!(tl_src[0].abs() < 1e-9 && tl_src[1].abs() < 1e-9);

        // Zoom in 2× (`zoom = 1.0` -> displayed 1000×2000) centered (`pan = [0, 0]`):
        // oriented vertical visible span is [0.25..0.75], which maps to source X `[1000..3000]`!
        xform.view.zoom = 1.0;
        let zoomed_crop = xform.visible_source_crop(vp, src);
        assert!((zoomed_crop.x - 1000.0).abs() < 1e-9);
        assert!((zoomed_crop.w - 2000.0).abs() < 1e-9);
        assert!(zoomed_crop.y.abs() < 1e-9 && (zoomed_crop.h - 2000.0).abs() < 1e-9);

        // Degenerate / NaN inputs return empty rects and None points safely.
        assert!(xform.source_to_viewport_rect([0.0, 600.0], src).is_empty());
        assert!(
            xform
                .source_to_viewport_rect(vp, [f64::NAN, 2000.0])
                .is_empty()
        );
        assert!(
            xform
                .visible_source_crop([f64::INFINITY, 600.0], src)
                .is_empty()
        );
        assert!(
            xform
                .viewport_to_source_point(vp, src, [f64::NAN, 0.0])
                .is_none()
        );
    }

    #[test]
    fn extreme_finite_geometry_never_emits_non_finite_values() {
        let view = ImageView {
            zoom: MAX_ABS_ZOOM,
            pan: [f64::MAX, f64::MAX],
            photo_scale: PhotoScale::Window,
        };
        let viewport = [f64::MAX, f64::MAX];
        let media = [f64::MIN_POSITIVE, f64::MIN_POSITIVE];
        let displayed = view.displayed(viewport, media);
        assert!(displayed.into_iter().all(|value| value.is_finite()));
        assert!(view.pixel_scale(viewport, media, f64::MAX).is_finite());

        let transform = PhotoViewportTransform::new(view, OrientationTransform::IDENTITY);
        let rect = transform.source_to_viewport_rect(viewport, [f64::MAX, f64::MAX]);
        assert!(
            [rect.x, rect.y, rect.w, rect.h]
                .into_iter()
                .all(|value| value.is_finite())
        );
        assert!(
            transform
                .viewport_to_source_point(viewport, [f64::MAX, f64::MAX], viewport)
                .is_none_or(|point| point.into_iter().all(|value| value.is_finite()))
        );
    }
}
