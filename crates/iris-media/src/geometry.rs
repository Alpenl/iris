//! Presentation only. A software mpv context reports a rotation tag but
//! leaves the pixels unrotated. OpenGL already applies the source rotation.
//! Neither path needs a filter graph or a hardware decoder reconfiguration.
use iris_core::{VideoAction, VideoAspect};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Transform {
    turns: u8,
    zoom_steps: i8,
    horizontal: bool,
    vertical: bool,
    aspect: VideoAspect,
}

impl Transform {
    pub(crate) fn apply(&mut self, action: VideoAction) {
        use VideoAction::*;
        use VideoAspect::*;
        match action {
            ZoomIn => self.zoom_steps = (self.zoom_steps + 1).min(8),
            ZoomOut => self.zoom_steps = (self.zoom_steps - 1).max(-8),
            RotateClockwise | RotateCounterclockwise => {
                self.turns = (self.turns + if action == RotateClockwise { 1 } else { 3 }) % 4;
                // Mirrors are chosen in display coordinates. Rotate an existing
                // mirror with the picture, then accept new flips on screen axes.
                std::mem::swap(&mut self.horizontal, &mut self.vertical);
            }
            FlipHorizontal => self.horizontal = !self.horizontal,
            FlipVertical => self.vertical = !self.vertical,
            Aspect(aspect) => self.aspect = aspect,
            CycleAspect => {
                self.aspect = match self.aspect {
                    Original => Ratio16x9,
                    Ratio16x9 => Ratio4x3,
                    Ratio4x3 => Ratio21x9,
                    Ratio21x9 => FillCrop,
                    FillCrop => Original,
                };
            }
        }
    }

    pub(crate) fn layout(self, width: i64, height: i64, degrees: i64) -> Option<VideoLayout> {
        if width <= 0 || height <= 0 || degrees % 90 != 0 {
            return None;
        }
        Some(VideoLayout {
            source: (width, height),
            source_turns: (degrees.rem_euclid(360) / 90) as u8,
            transform: self,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoLayout {
    source: (i64, i64),
    source_turns: u8,
    transform: Transform,
}

impl VideoLayout {
    /// Full display pixels, before any texture or surface size limit.
    pub fn display_pixels(self) -> (f32, f32) {
        let (w, h) = self.source;
        let raw = if self.swapped() {
            (h as f64, w as f64)
        } else {
            (w as f64, h as f64)
        };
        // Viewport zoom does not change native pixels or window placement.
        let (w, h) = self.fit_aspect(raw.0, raw.1).unwrap_or(raw);
        (w as f32, h as f32)
    }

    pub fn adjusted(self) -> bool {
        self.transform != Transform::default()
    }

    pub fn aspect(self) -> VideoAspect {
        self.transform.aspect
    }

    pub fn rotation(self) -> u16 {
        u16::from(self.transform.turns) * 90
    }

    pub fn mirrors(self) -> (bool, bool) {
        (self.transform.horizontal, self.transform.vertical)
    }

    pub(super) fn source_swapped(self) -> bool {
        !self.source_turns.is_multiple_of(2)
    }

    pub(super) fn swapped(self) -> bool {
        !(self.source_turns + self.transform.turns).is_multiple_of(2)
    }

    /// Center this size in the viewport and clip it for fill-crop. Overrides
    /// describe the picture before rotation, just like video-aspect-override.
    pub fn zoom(self) -> f64 {
        2f64.powf(f64::from(self.transform.zoom_steps) / 4.)
    }

    pub fn fit(self, width: f64, height: f64) -> Option<(f64, f64)> {
        let (w, h) = self.fit_aspect(width, height)?;
        let factor = self.zoom();
        let size = (w * factor, h * factor);
        (size.0.is_finite() && size.1.is_finite()).then_some(size)
    }

    pub fn fit_aspect(self, width: f64, height: f64) -> Option<(f64, f64)> {
        use VideoAspect::*;
        if !(width.is_finite() && height.is_finite() && width > 0. && height > 0.) {
            return None;
        }
        let ratio = match self.aspect() {
            Original | FillCrop => self.source.0 as f64 / self.source.1 as f64,
            Ratio16x9 => 16. / 9.,
            Ratio4x3 => 4. / 3.,
            Ratio21x9 => 21. / 9.,
        };
        let ratio = if self.swapped() { ratio.recip() } else { ratio };
        let fit_width = (width / height <= ratio) != (self.aspect() == FillCrop);
        let (w, h) = if fit_width {
            (width, width / ratio)
        } else {
            (height * ratio, height)
        };
        (w.is_finite() && h.is_finite()).then_some((w, h))
    }

    // Transpose, then reflect on the displayed axes. Only the software
    // rasterizer needs to include the file's own orientation here.
    fn axes(self, source_turns: u8) -> (bool, bool, bool) {
        let turns = (self.transform.turns + source_turns) % 4;
        (
            !turns.is_multiple_of(2),
            self.transform.horizontal ^ matches!(turns, 1 | 2),
            self.transform.vertical ^ matches!(turns, 2 | 3),
        )
    }

    /// Core Animation uses a centered anchor and y-up coordinates. The
    /// layer's unrotated bounds must be transposed before a quarter turn.
    #[cfg(any(test, target_os = "macos"))]
    pub fn layer(self, width: f64, height: f64) -> Option<((f64, f64), [f64; 4])> {
        let (w, h) = self.fit(width, height)?;
        let (swap, x, y) = self.axes(0);
        let x = if x { -1. } else { 1. };
        let y = if y { -1. } else { 1. };
        Some(if swap {
            ((h, w), [0., -y, -x, 0.])
        } else {
            ((w, h), [x, 0., 0., y])
        })
    }

    /// Only called on the media worker with a bounded software output. Keep
    /// the incoming image intact if the transpose cannot reserve its buffer.
    pub(super) fn orient_bgra(self, width: &mut u32, height: &mut u32, bgra: &mut Vec<u8>) -> bool {
        let (swap, x, y) = self.axes(self.source_turns);
        if !swap && !x && !y {
            return true;
        }
        let (w, h) = (*width as usize, *height as usize);
        if w == 0 || h == 0 || w.checked_mul(h).and_then(|n| n.checked_mul(4)) != Some(bgra.len()) {
            return false;
        }
        if swap {
            const TILE: usize = 32;
            const STRIDE: usize = TILE + 1;
            let mut rotated = Vec::new();
            if rotated.try_reserve_exact(bgra.len()).is_err() {
                return false;
            }
            rotated.resize(bgra.len(), 0);
            let pixels = bgra.as_chunks::<4>().0;
            let dst = rotated.as_chunks_mut::<4>().0;
            let mut tile = [[0_u8; 4]; TILE * STRIDE];
            for sy0 in (0..h).step_by(TILE) {
                let th = (h - sy0).min(TILE);
                let dst_col0 = if x { h - sy0 - th } else { sy0 };
                for sx0 in (0..w).step_by(TILE) {
                    let tw = (w - sx0).min(TILE);
                    let dst_row0 = if y { w - sx0 - tw } else { sx0 };
                    for dy in 0..th {
                        let src_row = &pixels[(sy0 + dy) * w + sx0..(sy0 + dy) * w + sx0 + tw];
                        let col = if x { th - 1 - dy } else { dy };
                        if y {
                            for (r, &px) in src_row.iter().rev().enumerate() {
                                tile[r * STRIDE + col] = px;
                            }
                        } else {
                            for (r, &px) in src_row.iter().enumerate() {
                                tile[r * STRIDE + col] = px;
                            }
                        }
                    }
                    for r in 0..tw {
                        let start = (dst_row0 + r) * h + dst_col0;
                        dst[start..start + th].copy_from_slice(&tile[r * STRIDE..r * STRIDE + th]);
                    }
                }
            }
            *bgra = rotated;
            std::mem::swap(width, height);
        } else if y && !x {
            // Single-pass SIMD row swap instead of reversing all pixels twice.
            let row_bytes = w * 4;
            let mut rest = bgra.as_mut_slice();
            while rest.len() >= 2 * row_bytes {
                let (top, tail) = rest.split_at_mut(row_bytes);
                let (mid, bottom) = tail.split_at_mut(tail.len() - row_bytes);
                top.swap_with_slice(bottom);
                rest = mid;
            }
        } else {
            let pixels = bgra.as_chunks_mut::<4>().0;
            if x && y {
                pixels.reverse();
            } else {
                for row in pixels.chunks_exact_mut(w) {
                    row.reverse();
                }
            }
        }
        true
    }
}

/// Applies a presentation transform directly to a tightly-packed BGRA buffer,
/// swapping `width` and `height` on quarter-turn rotations. Leaves the buffer
/// untouched if dimensions are invalid or allocation fails.
pub(crate) fn apply_frame_transform(
    transform: Transform,
    width: &mut u32,
    height: &mut u32,
    bgra: &mut Vec<u8>,
) -> bool {
    let Some(layout) = transform.layout(i64::from(*width), i64::from(*height), 0) else {
        return false;
    };
    layout.orient_bgra(width, height, bgra)
}

#[cfg(test)]
mod tests {
    use super::*;
    use VideoAction::*;

    fn pixels(layout: VideoLayout) -> (u32, u32, Vec<u8>) {
        let (mut w, mut h) = (3, 2);
        let mut data = (1..=6).flat_map(|v| [v, 100, 200, 255]).collect();
        assert!(layout.orient_bgra(&mut w, &mut h, &mut data));
        let values = data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| {
                assert_eq!(&p[1..], &[100, 200, 255]);
                p[0]
            })
            .collect();
        (w, h, values)
    }

    #[test]
    fn asymmetric_pixels_follow_the_display_axes_and_rotate_back() {
        let mut edit = Transform::default();
        for (action, expected) in [
            (RotateClockwise, (2, 3, vec![4, 1, 5, 2, 6, 3])),
            (FlipHorizontal, (2, 3, vec![1, 4, 2, 5, 3, 6])),
            (RotateCounterclockwise, (3, 2, vec![4, 5, 6, 1, 2, 3])),
            (FlipVertical, (3, 2, vec![1, 2, 3, 4, 5, 6])),
            (RotateCounterclockwise, (2, 3, vec![3, 6, 2, 5, 1, 4])),
            (RotateCounterclockwise, (3, 2, vec![6, 5, 4, 3, 2, 1])),
        ] {
            edit.apply(action);
            assert_eq!(pixels(edit.layout(3, 2, 0).unwrap()), expected);
        }
        let mut edit = Transform::default();
        edit.apply(FlipHorizontal);
        assert_eq!(
            pixels(edit.layout(3, 2, 90).unwrap()),
            (2, 3, vec![1, 4, 2, 5, 3, 6])
        );
        assert_eq!(
            pixels(edit.layout(3, 2, -90).unwrap()),
            (2, 3, vec![6, 3, 5, 2, 4, 1])
        );
    }

    #[test]
    fn zoom_changes_both_presentations_without_resizing_the_native_source() {
        let mut t = Transform::default();
        for _ in 0..4 {
            t.apply(VideoAction::ZoomIn);
        }
        let layout = t.layout(160, 90, 0).unwrap();
        assert_eq!(layout.fit(320., 180.), Some((640., 360.)));
        assert_eq!(layout.fit_aspect(320., 180.), Some((320., 180.)));
        assert_eq!(layout.layer(320., 180.).unwrap().0, (640., 360.));
        assert_eq!(layout.display_pixels(), (160., 90.));
        for _ in 0..4 {
            t.apply(VideoAction::ZoomOut);
        }
        assert_eq!(t, Transform::default());
    }

    #[test]
    fn native_layer_rotates_the_surface_only_once() {
        let mut edit = Transform::default();
        let layer = |edit: Transform, source| {
            edit.layout(3, 2, source)
                .unwrap()
                .layer(120., 120.)
                .unwrap()
        };
        assert_eq!(layer(edit, 90), ((80., 120.), [1., 0., 0., 1.]));
        edit.apply(RotateClockwise);
        assert_eq!(layer(edit, 0), ((120., 80.), [0., -1., 1., 0.]));
        edit.apply(FlipHorizontal);
        assert_eq!(layer(edit, 0), ((120., 80.), [0., -1., -1., 0.]));
        edit.apply(RotateCounterclockwise);
        assert_eq!(layer(edit, 0), ((120., 80.), [1., 0., 0., -1.]));
    }

    #[test]
    fn rotated_aspect_cycle_crops_to_the_viewport_and_restores_source() {
        let mut edit = Transform::default();
        edit.apply(RotateClockwise);
        for (w, h) in [
            (90., 160.),
            (120., 160.),
            (480. / 7., 160.),
            (120., 180.),
            (320. / 3., 160.),
        ] {
            edit.apply(CycleAspect);
            let (actual_w, actual_h) = edit.layout(3, 2, 0).unwrap().fit(120., 160.).unwrap();
            assert!((actual_w - w).abs() < 1e-6 && (actual_h - h).abs() < 1e-6);
        }
        assert_eq!(edit.aspect, VideoAspect::Original);
    }

    #[test]
    fn a_chosen_aspect_replaces_the_last_one_and_keeps_every_other_adjustment() {
        let mut transform = Transform::default();
        transform.apply(VideoAction::RotateClockwise);
        transform.apply(VideoAction::ZoomIn);
        let turned = transform;
        for aspect in [
            VideoAspect::Ratio21x9,
            VideoAspect::Ratio4x3,
            VideoAspect::Ratio4x3,
            VideoAspect::FillCrop,
        ] {
            transform.apply(VideoAction::Aspect(aspect));
            assert_eq!(transform, Transform { aspect, ..turned });
        }
        transform.apply(VideoAction::Aspect(VideoAspect::Original));
        assert_eq!(transform, turned);
    }

    #[test]
    fn window_commands_measure_display_pixels_before_texture_downscaling() {
        let mut edit = Transform::default();
        let raw = |e: Transform| e.layout(7680, 4320, 90).unwrap().display_pixels();
        assert_eq!(raw(edit), (4320., 7680.));
        edit.apply(RotateClockwise);
        assert_eq!(raw(edit), (7680., 4320.));
        edit.apply(CycleAspect);
        edit.apply(CycleAspect);
        assert_eq!(raw(edit), (5760., 4320.));
    }

    #[test]
    fn invalid_geometry_cannot_modify_the_original_buffer() {
        let edit = Transform::default();
        assert!(edit.layout(0, 2, 0).is_none());
        assert!(edit.layout(3, 2, 45).is_none());
        let layout = edit.layout(3, 2, 90).unwrap();
        assert!(layout.fit(0., 1.).is_none());
        assert!(layout.fit(20., f64::NAN).is_none());
        let mut bytes = vec![1, 2, 3, 4];
        let (mut w, mut h) = (u32::MAX, u32::MAX);
        assert!(!layout.orient_bgra(&mut w, &mut h, &mut bytes));
        assert_eq!(bytes, [1, 2, 3, 4]);
    }

    #[test]
    fn apply_frame_transform_handles_noop_and_incremental_rotations() {
        let mut w = 3;
        let mut h = 2;
        let mut bytes: Vec<u8> = (1..=6).flat_map(|v| [v, 0, 0, 255]).collect();
        assert!(apply_frame_transform(
            Transform::default(),
            &mut w,
            &mut h,
            &mut bytes
        ));
        assert_eq!((w, h), (3, 2));
        let mut cw = Transform::default();
        cw.apply(RotateClockwise);
        assert!(apply_frame_transform(cw, &mut w, &mut h, &mut bytes));
        assert_eq!((w, h), (2, 3));
        assert_eq!(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| p[0])
                .collect::<Vec<_>>(),
            vec![4, 1, 5, 2, 6, 3]
        );
    }
}
