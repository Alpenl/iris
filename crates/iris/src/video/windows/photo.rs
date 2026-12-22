//! The UI publishes the latest complete view. The existing D3D worker owns all GPU objects.

use std::sync::{Arc, Mutex, PoisonError, Weak};

use anyhow::{Result, anyhow, ensure};
use futures::channel::mpsc::UnboundedSender;
use iris_core::geometry::{OrientationTransform, RectF64};
use windows::Win32::{
    Foundation::POINT,
    Graphics::{
        Direct3D11::{D3D11_BOX, D3D11_TEXTURE2D_DESC, ID3D11Texture2D},
        DirectComposition::{
            DCOMPOSITION_BITMAP_INTERPOLATION_MODE, DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR,
            DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, DCOMPOSITION_BORDER_MODE_HARD,
            IDCompositionClip, IDCompositionSurface, IDCompositionTransform, IDCompositionVisual,
        },
        Dxgi::{
            Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM},
            IDXGISurface,
        },
    },
    UI::ColorSystem::{GetStandardColorSpaceProfileW, LCS_sRGB},
};
use windows::core::{IUnknown, Interface, PCWSTR, PWSTR};

use super::{Layout, Renderer, VideoReset, is_device_lost, physical_rect, skip_render_update};
use crate::platform::PhotoPixels;
use crate::video::PhotoPlane;

#[derive(Default)]
pub(super) struct Requests {
    planes: Arc<[PhotoPlane]>,
    // Consecutive mpv stills both have empty planes. The load generation
    // identifies each request, the Arc rejects superseded worker replies.
    mpv_generation: Option<u64>,
    pub(super) awaiting_present: bool,
    // No ownership of a failed decode. A different image can immediately try again.
    failed: Vec<Weak<()>>,
}

impl Requests {
    // A slow upload or a delayed ICC failure still belongs to the current
    // animation if only its pixels have advanced. New files and layout changes
    // must continue to supersede stale work.
    fn current(&self, request: &Arc<[PhotoPlane]>) -> bool {
        Arc::ptr_eq(request, &self.planes)
            || (request.len() == self.planes.len()
                && request.iter().zip(self.planes.iter()).all(|(a, b)| {
                    Arc::ptr_eq(&a.pixels.source_id, &b.pixels.source_id)
                        && a.same_background(b)
                        && a.clip == b.clip
                        && a.rect == b.rect
                        && a.orientation == b.orientation
                }))
    }

    pub(super) fn update(&mut self, requested: &[PhotoPlane]) -> (bool, bool) {
        let rejected = !requested.is_empty()
            && self.failed.len() == requested.len()
            && self
                .failed
                .iter()
                .zip(requested)
                .all(|(old, plane)| old.as_ptr() == Arc::as_ptr(&plane.pixels.source_id));
        let accepted = !rejected
            && requested.len() <= 2
            && requested
                .iter()
                .all(|p| !p.rect.is_empty() && !p.clip.is_empty());
        let next = if accepted { requested } else { &[] };
        let changed = self.planes.as_ref() != next;
        if changed {
            self.mpv_generation = None;
            self.awaiting_present = false;
            self.planes = Arc::from(next);
            if !next.is_empty() {
                self.failed.clear();
            }
        }
        (accepted, changed)
    }

    // Called when mpv has a decoded photo. Direct opens and transitions
    // from native or mpv content need the same first-buffer confirmation.
    pub(super) fn request_mpv(&mut self, generation: u64) -> bool {
        if self.mpv_generation == Some(generation) {
            return false;
        }
        self.planes = Arc::from([]);
        self.mpv_generation = Some(generation);
        self.awaiting_present = true;
        true
    }

    pub(super) fn presented(&mut self, request: &Arc<[PhotoPlane]>) {
        // An empty request may be superseded by a whole native → mpv round trip.
        if Arc::ptr_eq(request, &self.planes) {
            self.awaiting_present = false;
        }
    }

    fn reject(&mut self, request: &Arc<[PhotoPlane]>) -> bool {
        if !self.current(request) {
            return false;
        }
        self.failed = request
            .iter()
            .map(|plane| Arc::downgrade(&plane.pixels.source_id))
            .collect();
        self.planes = Arc::default();
        self.mpv_generation = None;
        self.awaiting_present = false;
        true
    }
}

pub(super) enum Draw {
    Native,
    Video,
    Handoff(Arc<[PhotoPlane]>),
}

/// The native layer has an sRGB output. Leave custom monitor conversions to mpv.
pub(super) fn supports_display(profile: Option<&str>) -> bool {
    let Some(path) = profile else { return false };
    if path.is_empty() {
        return false;
    }
    let mut buffer = [0u16; 1024];
    let mut bytes = std::mem::size_of_val(&buffer) as u32;
    // SAFETY: The destination is sized in bytes and lives through this synchronous call.
    let ok = unsafe {
        GetStandardColorSpaceProfileW(
            PCWSTR::null(),
            LCS_sRGB.0 as u32,
            Some(PWSTR(buffer.as_mut_ptr())),
            &mut bytes,
        )
    };
    ok.as_bool()
        && buffer.iter().position(|v| *v == 0).is_some_and(|n| {
            String::from_utf16(&buffer[..n])
                .is_ok_and(|standard| standard.eq_ignore_ascii_case(path))
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PhotoDrawFailure {
    /// Transient GPU device reset while display is sRGB: keep the pending photo
    /// request intact so the rebuilt D3D11 device re-uploads it natively.
    RecoverDevice,
    /// Permanent photo failure or non-sRGB display fallback (device still healthy).
    RejectAndContinue,
    /// Non-sRGB display fallback that also observed a lost GPU device.
    RejectAndRecoverDevice,
}

fn classify_photo_draw_error(srgb: bool, device_lost: bool) -> PhotoDrawFailure {
    match (srgb, device_lost) {
        (true, true) => PhotoDrawFailure::RecoverDevice,
        (false, true) => PhotoDrawFailure::RejectAndRecoverDevice,
        (_, false) => PhotoDrawFailure::RejectAndContinue,
    }
}

pub(super) struct Scene {
    request: Weak<[PhotoPlane]>,
    rect: [f64; 4],
    scale: f64,
    viewport: (u32, u32),
    uploads: Vec<(Weak<PhotoPixels>, IDCompositionSurface)>,
}

/// Returns true when the 2×2 linear transform maps source pixels 1:1 onto physical
/// device pixels along cardinal axes (unrotated, flipped, or 90°/270° rotated).
fn is_unit_axis_aligned(a0: [f32; 2], a1: [f32; 2]) -> bool {
    const EPS: f32 = 1e-3;
    let normal = (a0[0].abs() - 1.0).abs() <= EPS
        && a0[1].abs() <= EPS
        && a1[0].abs() <= EPS
        && (a1[1].abs() - 1.0).abs() <= EPS;
    let rotated = a0[0].abs() <= EPS
        && (a0[1].abs() - 1.0).abs() <= EPS
        && (a1[0].abs() - 1.0).abs() <= EPS
        && a1[1].abs() <= EPS;
    normal || rotated
}

/// DComp multiplies a row vector by a 3×2 matrix. Map the origin and both basis
/// vectors through EXIF first, then through the user transform in display space.
fn matrix(
    size: (u32, u32),
    exif: OrientationTransform,
    user: OrientationTransform,
    rect: RectF64,
    scale: f64,
) -> Option<[[f32; 2]; 3]> {
    if size.0 == 0 || size.1 == 0 || rect.is_empty() || !scale.is_finite() || scale <= 0. {
        return None;
    }
    let map = |u, v| {
        let [x, y] = exif.map_source_norm(u, v);
        let [x, y] = user.map_source_norm(x, y);
        [(rect.x + x * rect.w) * scale, (rect.y + y * rect.h) * scale]
    };
    let origin = map(0., 0.);
    let axis =
        |pt: [f64; 2], n: u32| std::array::from_fn(|i| ((pt[i] - origin[i]) / f64::from(n)) as f32);
    let a0 = axis(map(1., 0.), size.0);
    let a1 = axis(map(0., 1.), size.1);
    // At 1:1 physical scale under fractional DPI (e.g. 175% with odd viewport height),
    // a centered even-sized image lands on a half-pixel offset (e.g. -986.5) and causes
    // DComp linear filtering to blur 1px details. Snap 1:1 origin to whole physical pixels.
    let snapped_origin = if is_unit_axis_aligned(a0, a1) {
        origin.map(|v| v.round() as f32)
    } else {
        origin.map(|v| v as f32)
    };
    let result = [a0, a1, snapped_origin];
    result
        .iter()
        .flatten()
        .all(|v| v.is_finite())
        .then_some(result)
}

fn clip_bounds(clip: RectF64, size: (u32, u32), scale: f64) -> Option<[f32; 4]> {
    // Adjacent panes must snap their shared edge to the same device pixel.
    let snap = |value: f64, limit: u32| (value * scale).round().clamp(0., f64::from(limit)) as f32;
    let bounds = [
        snap(clip.x, size.0),
        snap(clip.y, size.1),
        snap(clip.x + clip.w, size.0),
        snap(clip.y + clip.h, size.1),
    ];
    (bounds[0] < bounds[2] && bounds[1] < bounds[3]).then_some(bounds)
}

// The active pane is last, covering the whole viewport or its right half.
// These logical edges come from the same GPUI measurement, before DPI rounding.
fn matches_viewport(planes: &[PhotoPlane], [_, _, width, height]: [f64; 4]) -> bool {
    planes.last().is_some_and(|plane| {
        plane.clip.x + plane.clip.w == width && plane.clip.y + plane.clip.h == height
    })
}

impl Renderer {
    fn upload(&self, pixels: &Arc<PhotoPixels>) -> Result<IDCompositionSurface> {
        if let Some(scene) = &self.photos
            && let Some((_, surface)) = scene
                .uploads
                .iter()
                .find(|(old, _)| old.as_ptr() == Arc::as_ptr(pixels))
        {
            return Ok(surface.clone());
        }
        let (w, h) = pixels.storage_size();
        ensure!(
            (1..=8192).contains(&w) && (1..=8192).contains(&h),
            "invalid photo dimensions"
        );
        let pitch = w * 4;
        ensure!(
            pixels.bgra.len() == (pitch * h) as usize,
            "invalid photo stride"
        );
        // SAFETY: The worker is the only user of the immediate context. BeginDraw may
        // return an atlas offset rather than an origin-aligned texture. Validate both
        // axes before passing D3D the tightly packed premultiplied BGRA allocation.
        unsafe {
            let surface = self.comp.CreateSurface(
                w,
                h,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )?;
            let mut offset = POINT::default();
            let dest: IDXGISurface = surface.BeginDraw(None, &mut offset)?;
            let write = (|| -> Result<()> {
                let texture: ID3D11Texture2D = dest.cast()?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                texture.GetDesc(&mut desc);
                let left = u32::try_from(offset.x)?;
                let top = u32::try_from(offset.y)?;
                ensure!(
                    left + w <= desc.Width
                        && top + h <= desc.Height
                        && desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM,
                    "invalid photo surface region"
                );
                let region = D3D11_BOX {
                    left,
                    top,
                    front: 0,
                    right: left + w,
                    bottom: top + h,
                    back: 1,
                };
                self._context.UpdateSubresource(
                    &texture,
                    0,
                    Some(&region),
                    pixels.bgra.as_ptr().cast(),
                    pitch,
                    0,
                );
                self._device.GetDeviceRemovedReason()?;
                Ok(())
            })();
            drop(dest);
            let end = surface.EndDraw();
            write?;
            end?;
            Ok(surface)
        }
    }

    fn photo_visual(
        &self,
        pixels: &Arc<PhotoPixels>,
        values: [[f32; 2]; 3],
        interpolation: DCOMPOSITION_BITMAP_INTERPOLATION_MODE,
        uploads: &mut Vec<(Weak<PhotoPixels>, IDCompositionSurface)>,
    ) -> Result<IDCompositionVisual> {
        // Reuse the same backing texture in both panes, and across animation
        // frames via upload's previous-scene lookup.
        let surface = if let Some((_, surface)) = uploads
            .iter()
            .find(|(old, _)| old.as_ptr() == Arc::as_ptr(pixels))
        {
            surface.clone()
        } else {
            let surface = self.upload(pixels)?;
            uploads.push((Arc::downgrade(pixels), surface.clone()));
            surface
        };
        // SAFETY: The render worker owns the visual, texture and transform on this device.
        unsafe {
            let transform = self.comp.CreateMatrixTransform()?;
            for (row, pair) in values.into_iter().enumerate() {
                for (column, value) in pair.into_iter().enumerate() {
                    transform.SetMatrixElement2(row as i32, column as i32, value)?;
                }
            }
            let visual = self.comp.CreateVisual()?;
            visual.SetBitmapInterpolationMode(interpolation)?;
            visual.SetBorderMode(DCOMPOSITION_BORDER_MODE_HARD)?;
            let affine: &IDCompositionTransform = &transform;
            visual.SetTransform(affine)?;
            visual.SetContent(&surface)?;
            Ok(visual)
        }
    }

    fn compose(
        &mut self,
        layout: Layout,
        pending: &Mutex<Requests>,
        planes: &Arc<[PhotoPlane]>,
    ) -> Result<()> {
        // Prepaint publishes the new viewport before the UI resizes the panes.
        // Keep the last scene until the matching request wakes us. Clipping a
        // stale right pane to a smaller window could reject both photo sources.
        if !matches_viewport(planes, layout.rect) {
            return Ok(());
        }
        let request = Arc::downgrade(planes);
        let (ox, oy, viewport) = physical_rect(layout.rect, layout.scale, layout.client_size);
        if self.photos.as_ref().is_some_and(|s| {
            s.request.ptr_eq(&request)
                && s.rect == layout.rect
                && s.scale == layout.scale
                && s.viewport == viewport
        }) {
            // Re-attach the DComp visual if a prior zero-area frame detached it.
            // SAFETY: Only this render worker owns the DComp visual tree.
            unsafe { self.attach_visual(true)? };
            return Ok(());
        }
        let mut uploads = Vec::with_capacity(planes.len() + 1);
        // SAFETY: Build a detached visual tree first. All resources belong to this DComp
        // device and stay on this thread. No partially built pane can obscure playback.
        unsafe {
            let group = self.comp.CreateVisual()?;
            for plane in planes.iter() {
                let background = plane
                    .background_layout()
                    .and_then(|(texture, visible, side)| {
                        clip_bounds(visible, viewport, layout.scale)
                            .map(|bounds| (texture, bounds, side))
                    });
                let [left, top, right, bottom] = background
                    .map(|(_, bounds, _)| bounds)
                    .or_else(|| clip_bounds(plane.clip, viewport, layout.scale))
                    .ok_or_else(|| anyhow!("empty photo clip"))?;
                let values = matrix(
                    plane.pixels.storage_size(),
                    plane.pixels.exif,
                    plane.orientation,
                    plane.rect,
                    layout.scale,
                )
                .ok_or_else(|| anyhow!("invalid photo transform"))?;
                let clip = self.comp.CreateRectangleClip()?;
                clip.SetLeft2(left)?;
                clip.SetTop2(top)?;
                clip.SetRight2(right)?;
                clip.SetBottom2(bottom)?;
                let panel = self.comp.CreateVisual()?;
                let bounds: &IDCompositionClip = &clip;
                panel.SetClip(bounds)?;
                panel.SetBorderMode(DCOMPOSITION_BORDER_MODE_HARD)?;
                let image = self.photo_visual(
                    &plane.pixels,
                    values,
                    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR,
                    &mut uploads,
                )?;
                if let Some((texture, _, side)) = background {
                    let extent = ((side * layout.scale) as f32)
                        .max(right - left)
                        .max(bottom - top);
                    let step = extent / texture.size.0 as f32;
                    let backing = self.photo_visual(
                        texture,
                        [[step, 0.], [0., step], [left, top]],
                        DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                        &mut uploads,
                    )?;
                    panel.AddVisual(&backing, false, None)?;
                    panel.AddVisual(&image, true, &backing)?;
                } else {
                    panel.AddVisual(&image, false, None)?;
                }
                group.AddVisual(&panel, true, None)?;
            }
            if !pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .current(planes)
            {
                return Ok(());
            }
            // Keep the opaque black backdrop. Mark the visual as changed before any
            // fallible swap so the normal draw path can always restore mpv's content.
            self.photos = Some(Scene {
                request,
                rect: layout.rect,
                scale: layout.scale,
                viewport,
                uploads,
            });
            self.visual.SetTransform(None::<&IDCompositionTransform>)?;
            self.visual.SetClip(None::<&IDCompositionClip>)?;
            self.visual.SetContent(None::<&IUnknown>)?;
            self.visual.RemoveAllVisuals()?;
            self.visual.SetOffsetX2(ox)?;
            self.visual.SetOffsetY2(oy)?;
            self.visual.AddVisual(&group, false, None)?;
            self.attach_visual(false)?;
            self.comp.Commit()?;
        }
        Ok(())
    }

    pub(super) fn draw_photos(
        &mut self,
        layout: Layout,
        pending: &Mutex<Requests>,
        srgb: bool,
        reset: &UnboundedSender<VideoReset>,
    ) -> Result<Draw> {
        let (request, awaiting_present) = {
            let r = pending.lock().unwrap_or_else(PoisonError::into_inner);
            (r.planes.clone(), r.awaiting_present)
        };
        if !request.is_empty() {
            self.presented = super::PresentedFrame::Empty;
            let result = if srgb {
                // The previous mpv buffer predates this native scene and
                // cannot satisfy its eventual return to playback. A frame
                // drained under this scene can still be drawn after it.
                if self.photos.is_none() {
                    self.has_frame = false;
                }
                self.has_frame |= skip_render_update(&self.render)?;
                self.compose(layout, pending, &request)
            } else {
                Err(anyhow!("photo needs display ICC conversion"))
            };
            match result {
                Ok(()) => return Ok(Draw::Native),
                Err(error) => {
                    let failure =
                        classify_photo_draw_error(srgb, is_device_lost(&error, &self._device));
                    if failure == PhotoDrawFailure::RecoverDevice {
                        return Err(error);
                    }
                    if pending
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .reject(&request)
                    {
                        // A custom monitor is a normal fallback. Profile errors
                        // are reported once per outage by DisplayProfile.
                        if srgb {
                            log::warn!("native photo unavailable: {error:#}");
                        }
                        let _ = reset.unbounded_send(VideoReset {
                            restored_vid: false,
                            photo_failed: true,
                        });
                    }
                    if failure == PhotoDrawFailure::RejectAndRecoverDevice {
                        return Err(error);
                    }
                }
            }
        }
        if self.photos.is_some() {
            // SAFETY: The next normal frame presents and commits swapchain plus offsets together.
            unsafe {
                self.visual.RemoveAllVisuals()?;
                if !srgb {
                    // Reveal the black backdrop now. An mpv load or present may
                    // fail and must not leave the unconverted photo on screen.
                    self.comp.Commit()?;
                }
            }
            self.photos = None;
            self.presented = super::PresentedFrame::Empty;
        }
        Ok(if awaiting_present {
            Draw::Handoff(request)
        } else {
            Draw::Video
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECT: RectF64 = RectF64 {
        x: -25.,
        y: 10.,
        w: 200.,
        h: 150.,
    };

    #[test]
    fn photo_matrix_applies_exif_then_display_flip_at_fractional_dpi() {
        let exif = OrientationTransform::from_exif_orientation(6);
        let flip = OrientationTransform::from_exif_orientation(2);
        let result = matrix((4, 2), exif, flip, RECT, 1.5).unwrap();
        assert_eq!(result, [[0., 56.25], [150., 0.], [-37.5, 15.]]);
        assert!(matrix((0, 2), exif, flip, RECT, 1.).is_none());
        assert!(matrix((2, 2), exif, flip, RECT, f64::INFINITY).is_none());
    }

    #[test]
    fn photo_matrix_snaps_centered_1to1_origin_to_whole_physical_pixels_under_fractional_dpi() {
        // 4096×3072 centered at 1:1 in a 175% DPI viewport with odd physical height 1099px:
        // physical origin_y = (1099 - 3072) / 2 = -986.5 would blur 1px horizontal bars.
        let scale = 1.75;
        let rect = RectF64 {
            x: (1680.0 - 4096.0) / (2.0 * scale),
            y: (1099.0 - 3072.0) / (2.0 * scale),
            w: 4096.0 / scale,
            h: 3072.0 / scale,
        };
        let result = matrix(
            (4096, 3072),
            OrientationTransform::IDENTITY,
            OrientationTransform::IDENTITY,
            rect,
            scale,
        )
        .unwrap();
        assert_eq!(result[0], [1.0, 0.0]);
        assert_eq!(result[1], [0.0, 1.0]);
        assert_eq!(result[2][0].fract(), 0.0);
        assert_eq!(result[2][1].fract(), 0.0);
        assert_eq!(result[2], [-1208.0, -986.0]);
    }

    #[test]
    fn photo_compare_clips_share_the_exact_edge_without_exceeding_the_viewport() {
        let left = RectF64 {
            x: 0.,
            y: 0.,
            w: 401.,
            h: 250.,
        };
        let right = RectF64 { x: 401., ..left };
        assert_eq!(
            clip_bounds(left, (1002, 312), 1.25),
            Some([0., 0., 501., 312.])
        );
        assert_eq!(
            clip_bounds(right, (1002, 312), 1.25),
            Some([501., 0., 1002., 312.])
        );
        assert!(clip_bounds(RectF64::ZERO, (1002, 312), 1.25).is_none());
        assert!(!supports_display(None));
        assert!(!supports_display(Some("")));
        assert!(!supports_display(Some("private-display.icm")));
    }

    #[test]
    fn restore_waits_for_matching_photo_panes_without_rejecting_their_sources() {
        let pixels = crate::platform::photo_from_rgba(image::RgbaImage::new(1, 1)).unwrap();
        let plane = |x, w, h| PhotoPlane {
            pixels: pixels.clone(),
            background: None,
            clip: RectF64 { x, y: 0., w, h },
            rect: RECT,
            orientation: OrientationTransform::IDENTITY,
        };
        let mut requests = Requests::default();
        let maximized = [0., 0., 1920., 1080.];
        let restored = [20., 40., 800., 600.];
        let old = [plane(0., 960., 1080.), plane(960., 960., 1080.)];
        assert_eq!(requests.update(&old), (true, true));
        assert!(matches_viewport(&requests.planes, maximized));
        assert!(clip_bounds(old[1].clip, (800, 600), 1.).is_none());
        assert!(!matches_viewport(&requests.planes, restored));

        let current = [plane(0., 400., 600.), plane(400., 400., 600.)];
        assert_eq!(requests.update(&current), (true, true));
        assert!(matches_viewport(&requests.planes, restored));
        assert!(!matches_viewport(&requests.planes, maximized));
        assert_eq!(requests.update(&[plane(0., 800., 600.)]), (true, true));
        assert!(matches_viewport(&requests.planes, restored));
        assert!(!matches_viewport(&requests.planes, [0., 0., 800., 601.]));
    }

    #[test]
    fn photo_direct_and_consecutive_mpv_loads_require_distinct_presentations() {
        let mut requests = Requests::default();
        assert!(requests.request_mpv(1));
        let prior = requests.planes.clone();
        assert!(!requests.request_mpv(1));
        assert!(requests.awaiting_present);
        assert!(requests.request_mpv(2));
        requests.presented(&prior);
        assert!(requests.awaiting_present);
        let current = requests.planes.clone();
        requests.presented(&current);
        assert!(!requests.request_mpv(2));
        assert!(!requests.awaiting_present);
    }

    #[test]
    fn photo_failure_only_rejects_the_current_request_and_preserves_video_fallback() {
        use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
        let path = std::env::temp_dir().join(format!("iris-dcomp-{}.png", std::process::id()));
        PngEncoder::new(std::fs::File::create_new(&path).unwrap())
            .write_image(&[255, 0, 0], 1, 1, ExtendedColorType::Rgb8)
            .unwrap();
        let first = crate::platform::decode_photo(&path, 1, None);
        let next = crate::platform::decode_photo(&path, 1, None);
        std::fs::remove_file(path).unwrap();
        let plane = PhotoPlane {
            pixels: first.unwrap(),
            background: None,
            clip: RECT,
            rect: RECT,
            orientation: OrientationTransform::IDENTITY,
        };
        let next = PhotoPlane {
            pixels: next.unwrap(),
            ..plane.clone()
        };
        let mut requests = Requests::default();
        let single = std::slice::from_ref(&plane);
        assert_eq!(requests.update(single), (true, true));
        assert_eq!(requests.update(single), (true, false));
        let stale = requests.planes.clone();
        let light = PhotoPlane {
            background: crate::video::photo_background_pixels(
                iris_core::photo::PhotoBackground::Light,
            )
            .unwrap(),
            ..plane.clone()
        };
        assert_eq!(requests.update(&[light]), (true, true));
        assert!(!requests.reject(&stale));
        let pair = [plane.clone(), next.clone()];
        assert_eq!(requests.update(&pair), (true, true));
        assert!(!requests.reject(&stale));
        let current = requests.planes.clone();
        assert!(requests.reject(&current));
        assert!(requests.planes.is_empty());
        assert_eq!(requests.update(&pair), (false, false));
        let mut next_frame = crate::platform::photo_from_rgba(image::RgbaImage::new(1, 1)).unwrap();
        Arc::get_mut(&mut next_frame).unwrap().source_id = next.pixels.source_id.clone();
        let later = PhotoPlane {
            pixels: next_frame,
            ..next.clone()
        };
        assert_eq!(requests.update(std::slice::from_ref(&next)), (true, true));
        let pending = requests.planes.clone();
        assert_eq!(requests.update(std::slice::from_ref(&later)), (true, true));
        assert!(requests.reject(&pending));
        assert_eq!(requests.update(&[later]), (false, false));
        assert_eq!(requests.update(&[next]), (false, false));
        assert_eq!(requests.update(single), (true, true));
        assert_eq!(requests.update(&[]), (true, true));
        assert!(requests.planes.is_empty());
        assert!(requests.request_mpv(1));
        let prior = requests.planes.clone();
        assert!(requests.awaiting_present);
        assert_eq!(requests.update(&[]), (true, false));
        assert!(requests.awaiting_present);
        assert_eq!(requests.update(single), (true, true));
        assert!(!requests.awaiting_present);
        assert_eq!(requests.update(&[]), (true, true));
        assert!(requests.request_mpv(2));
        requests.presented(&prior);
        assert!(requests.awaiting_present);
        let current = requests.planes.clone();
        requests.presented(&current);
        assert!(!requests.awaiting_present);
    }

    #[test]
    fn device_lost_on_srgb_display_recovers_without_rejecting_native_photo() {
        assert_eq!(
            classify_photo_draw_error(true, true),
            PhotoDrawFailure::RecoverDevice
        );
        assert_eq!(
            classify_photo_draw_error(true, false),
            PhotoDrawFailure::RejectAndContinue
        );
        assert_eq!(
            classify_photo_draw_error(false, false),
            PhotoDrawFailure::RejectAndContinue
        );
        assert_eq!(
            classify_photo_draw_error(false, true),
            PhotoDrawFailure::RejectAndRecoverDevice
        );
    }
}
