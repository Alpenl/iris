//! Native photos and animations stay below GPUI. All filesystem checks and decoding run on
//! the background executor. Only the playback generation can commit an open.
mod animation;
pub(super) use animation::Decoded;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use futures::lock::Mutex;
use gpui::Context;
use iris_app::catalog::{CachedPhotoEntry, DEFAULT_PHOTO_CACHE_BYTES, PhotoPrefetchRole};
use iris_core::geometry::{ImageView, OrientationTransform, PhotoViewportTransform, RectF64};
use iris_core::library::Kind;
use iris_core::player::Prepared;

use super::WindowShell;
use super::photo_controls::Reference;
use crate::platform::{self, PhotoPixels};
use crate::video::PhotoPlane;
use iris_core::photo::{FileVersion, is_preview_format};

const PREVIEW: u32 = 1024;

#[derive(Clone)]
pub(super) struct Frame {
    path: PathBuf,
    version: FileVersion,
    pixels: Arc<PhotoPixels>,
    animated: bool,
}

impl Frame {
    pub(super) fn select(&self, item: &mut Prepared) -> bool {
        item.target() == Some(self.path.as_path())
            && item.photo_version() == Some(&self.version)
            && match self.pixels.preview {
                Some(info) => {
                    item.select_preview(info.stored, info.orientation, self.pixels.source)
                }
                None => item.select_native_photo(self.pixels.source),
            }
    }

    fn edge(&self) -> u32 {
        self.pixels.size.0.max(self.pixels.size.1)
    }

    fn plane(
        &self,
        clip: RectF64,
        view: ImageView,
        orientation: OrientationTransform,
        background: Option<Arc<PhotoPixels>>,
    ) -> PhotoPlane {
        let (w, h) = self.pixels.source;
        let mut rect = PhotoViewportTransform::new(view, orientation)
            .source_to_viewport_rect([clip.w, clip.h], [f64::from(w), f64::from(h)]);
        rect.x += clip.x;
        rect.y += clip.y;
        PhotoPlane {
            pixels: self.pixels.clone(),
            background,
            clip,
            rect,
            orientation,
        }
    }
}

/// Serialize codecs per window. The cancellation flag also covers privacy,
/// closing and in-flight work already inside ImageIO/WIC.
#[derive(Clone, Default)]
pub(super) struct DecodeScope {
    lock: Arc<Mutex<()>>,
    cancelled: Arc<AtomicBool>,
}

impl DecodeScope {
    pub(super) fn live(&self) -> bool {
        !self.cancelled.load(Ordering::Acquire)
    }

    fn cancel(&mut self) -> bool {
        let old = std::mem::take(&mut self.cancelled);
        old.store(true, Ordering::Release);
        Arc::strong_count(&old) > 1
    }

    async fn decode(
        &self,
        path: PathBuf,
        edge: u32,
        expected: Option<&FileVersion>,
        source: Option<(u32, u32)>,
    ) -> Option<Frame> {
        let _guard = self.lock.lock().await;
        if !self.live() {
            return None;
        }
        let version = FileVersion::read(&path)?;
        if expected.is_some_and(|v| *v != version) || !self.live() {
            return None;
        }
        let pixels = if is_preview_format(&path) {
            platform::decode_preview(&path, &version, &self.cancelled)?
        } else {
            platform::decode_photo(&path, edge, source)?
        };
        if !self.live() || FileVersion::read(&path)? != version {
            return None;
        }
        Some(Frame {
            animated: false,
            path,
            version,
            pixels,
        })
    }
}

/// Own cancellation until the new window takes over. Failed session or
/// surface creation can drop the launch action while a codec is running.
pub(super) struct LaunchDecode(DecodeScope);

impl LaunchDecode {
    pub(super) fn begin() -> (Self, PhotoRequest) {
        let scope = DecodeScope::default();
        let request = PhotoRequest {
            scope: scope.clone(),
            cached: None,
        };
        (Self(scope), request)
    }

    pub(super) fn attach(mut self, photos: &mut NativePhotos) {
        std::mem::swap(&mut photos.scope, &mut self.0);
    }
}

impl Drop for LaunchDecode {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

pub(super) struct PhotoRequest {
    pub(super) scope: DecodeScope,
    cached: Option<Frame>,
}

impl PhotoRequest {
    pub(super) async fn resolve(self, prepared: &Prepared) -> Option<(Frame, bool)> {
        if prepared.kind() != Some(Kind::Photo) || !self.scope.live() {
            return None;
        }
        let path = prepared.target()?;
        let version = prepared.photo_version()?;
        if let Some(hit) = self.cached
            && hit.path == path
            && hit.version == *version
            && FileVersion::read(path)? == *version
            && self.scope.live()
        {
            return Some((hit, true));
        }
        self.scope
            .decode(path.into(), PREVIEW, Some(version), None)
            .await
            .map(|f| (f, false))
    }
}

#[derive(Default)]
pub(super) struct NativePhotos {
    pub(super) background: Option<Arc<PhotoPixels>>,
    pub(super) keep_view: bool,
    pub(super) peek: Option<(String, ImageView)>,
    pub(super) reference: Option<Reference>,
    current: Option<Frame>,
    animation: Option<animation::Animation>,
    // The displayed image survives clearing history, but must never become
    // a cache entry or reference in a later privacy epoch.
    pub(super) reusable: bool,
    rejected: Option<Weak<PhotoPixels>>,
    cached: VecDeque<Frame>,
    scope: DecodeScope,
    pub(super) direction: isize,
    requested: u32,
    upgrading: bool,
    // Identity of the current high-resolution upgrade. A foreground install
    // can retire an older worker while its decode is still running, and that
    // worker must not clear a newer request's in-flight marker.
    upgrade_token: u64,
    hits: u64,
    misses: u64,
    cancelled: u64,
    discarded: u64,
    evicted: u64,
}

impl Drop for NativePhotos {
    fn drop(&mut self) {
        self.scope.cancel();
    }
}

impl NativePhotos {
    pub(super) fn pin(&self, orientation: Option<OrientationTransform>) -> Option<Reference> {
        Some(Reference {
            frame: self.current.clone()?,
            orientation: orientation?,
            requested: 0,
        })
    }

    pub(super) fn comparing(&self) -> bool {
        self.reference.is_some()
    }

    pub(super) fn output_size(&self) -> Option<(i64, i64)> {
        self.current
            .as_ref()
            .map(|f| (f.pixels.size.0.into(), f.pixels.size.1.into()))
    }

    pub(super) fn labels(&self) -> Option<[String; 2]> {
        let name = |frame: &Frame| {
            frame
                .path
                .file_name()
                .map(|name| name.to_string_lossy().replace(['\r', '\n', '\t'], " "))
        };
        Some([
            name(&self.reference.as_ref()?.frame)?,
            name(self.current.as_ref()?)?,
        ])
    }

    // Cancel pending opens, upgrades and prefetches. The foreground stream
    // still owns the displayed frame until a replacement actually commits.
    pub(super) fn cancel(&mut self) {
        if let Some(pin) = &mut self.reference {
            pin.requested = 0;
        }
        if self.scope.cancel() {
            self.cancelled += 1;
        }
        self.invalidate_upgrade();
        self.requested = 0;
    }

    /// Resets all viewer-scoped photo state (current frame, animation, comparison pin,
    /// view-preservation toggle, peek zoom snapshot, rejection marker, navigation direction,
    /// and cached/in-flight decodes). Leaves `background` untouched because it caches the
    /// renderer backdrop texture derived from the user's `photo_background` preference.
    pub(super) fn clear_viewer(&mut self) {
        self.animation = None;
        self.current = None;
        self.keep_view = false;
        self.peek = None;
        self.rejected = None;
        self.direction = 0;
        self.clear_history();
    }

    pub(super) fn clear_history(&mut self) {
        self.reference = None;
        self.reusable = false;
        self.cancel();
        self.evicted += self.cached.len() as u64;
        self.cached.clear();
    }

    pub(super) fn request(&self, path: &Path) -> PhotoRequest {
        // Windows canonicalize() may have supplied a verbatim prefix that
        // prepare() removes. Use the catalog's I/O-free URI rules for lookup,
        // retaining literal and long paths. The worker still checks FileVersion.
        #[cfg(windows)]
        let key = iris_core::media_uri::MediaUri::from(path);
        #[cfg(windows)]
        let path = key.as_local_path().unwrap_or(path);
        let cached = self
            .cached
            .iter()
            .chain(self.current.iter())
            .chain(self.reference.iter().map(|pin| &pin.frame))
            .find(|f| self.reusable && !f.animated && f.path == path)
            .cloned();
        PhotoRequest {
            cached,
            scope: self.scope.clone(),
        }
    }

    pub(super) fn install(&mut self, (frame, hit): (Frame, bool), reusable: bool) {
        self.animation = None;
        self.invalidate_upgrade();
        if hit {
            self.hits += 1;
        } else {
            self.misses += 1;
        }
        if self
            .reference
            .as_ref()
            .is_some_and(|pin| pin.frame.path.parent() != frame.path.parent())
        {
            self.reference = None;
        }
        self.cached.retain(|f| f.path != frame.path);
        if let Some(old) = self.current.take()
            && reusable
            && self.reusable
            && !old.animated
            && old.path != frame.path
            && self
                .reference
                .as_ref()
                .is_none_or(|pin| pin.frame.path != old.path)
        {
            self.cached.push_back(old);
        }
        self.current = Some(frame);
        self.reusable = reusable;
        self.rejected = None;
        self.requested = 0;
    }

    fn invalidate_upgrade(&mut self) {
        self.upgrade_token = self.upgrade_token.wrapping_add(1);
        self.upgrading = false;
    }

    fn begin_upgrade(&mut self) -> u64 {
        self.upgrade_token = self.upgrade_token.wrapping_add(1);
        self.upgrading = true;
        self.upgrade_token
    }

    fn complete_upgrade(&mut self, token: u64) -> bool {
        if self.upgrade_token != token {
            return false;
        }
        self.upgrading = false;
        true
    }

    fn reset_upgrade_request(&mut self, pinned: bool) {
        // A generation fence discarded this request before it could publish
        // pixels. Let the next sync issue a fresh decode instead of treating
        // the old edge as an already-completed request. The comparison pane
        // owns a separate request marker from the current frame.
        if pinned {
            if let Some(reference) = &mut self.reference {
                reference.requested = 0;
            }
        } else {
            self.requested = 0;
        }
    }

    fn cached_entries(&self) -> Vec<CachedPhotoEntry> {
        self.cached
            .iter()
            .chain(self.current.iter())
            .enumerate()
            .map(|(index, f)| CachedPhotoEntry {
                path: f.path.clone(),
                bytes: f.pixels.bytes,
                last_used_seq: index as u64,
            })
            .collect()
    }

    /// Commit one completed neighbour decode without allowing a navigation
    /// race to retain the same path twice. A path that became the visible
    /// frame or comparison reference no longer belongs in the neighbour cache.
    fn cache_prefetched(&mut self, frame: Frame) {
        self.cached.retain(|old| old.path != frame.path);
        if self
            .current
            .as_ref()
            .is_some_and(|current| current.path == frame.path)
            || self
                .reference
                .as_ref()
                .is_some_and(|reference| reference.frame.path == frame.path)
        {
            return;
        }
        self.cached.push_back(frame);
    }
}

// Only one attempt for a stable target. Zooming out or cancelling a
// generation lets a later zoom retry after memory pressure subsides.
fn needs_upgrade(edge: u32, available: u32, requested: &mut u32) -> bool {
    if edge <= available {
        *requested = 0;
        return false;
    }
    if *requested == edge {
        return false;
    }
    *requested = edge;
    true
}

fn covers_view(plane: &PhotoPlane, backing: f64) -> bool {
    let (w, h) = plane.pixels.size;
    let (sw, sh) = plane.pixels.source;
    let visible = (plane.rect.w.max(plane.rect.h) * backing).round() as u32;
    w.max(h) >= visible.min(sw.max(sh))
}

fn desired_edge(plane: &PhotoPlane, backing: f64) -> u32 {
    let source = plane.pixels.source;
    let edge = (plane.rect.w.max(plane.rect.h) * backing).ceil() as u32;
    (edge.saturating_add(127).min(8192) / 128 * 128).min(source.0.max(source.1))
}

impl WindowShell {
    pub(super) fn photo_plane(&self) -> Option<PhotoPlane> {
        let session = self.playback_view();
        let rotate_cw = session.native_photo_rotation()?;
        let frame = self.photos.current.as_ref()?;
        if session.current()? != frame.path {
            return None;
        }
        let (h, v) = session.display_flips();
        let swapped = rotate_cw % 180 == 90;
        let orientation = OrientationTransform {
            rotate_cw,
            hflip: if swapped { v } else { h },
            vflip: if swapped { h } else { v },
        }
        .normalized();
        let ([w, h], _) = self.image_geometry();
        let clip = RectF64 {
            x: if self.photos.comparing() { w } else { 0. },
            y: 0.,
            w,
            h,
        };
        (!clip.is_empty()).then(|| {
            frame.plane(
                clip,
                self.active().image,
                orientation,
                self.photos.background.clone(),
            )
        })
    }

    fn reference_plane(&self, active: &PhotoPlane) -> Option<PhotoPlane> {
        let pin = self.photos.reference.as_ref()?;
        let clip = RectF64 {
            x: 0.,
            ..active.clip
        };
        let (w, h) = pin.frame.pixels.source;
        let (w, h) = pin.orientation.transformed_dimensions(w, h);
        let mut view = self.active().image;
        view.sync_photo_viewport(
            [clip.w, clip.h],
            [f64::from(w), f64::from(h)],
            self.photo_backing_scale(),
        );
        Some(
            pin.frame
                .plane(clip, view, pin.orientation, active.background.clone()),
        )
    }

    pub(super) fn photo_preview_label(&self) -> Option<&'static str> {
        if self.media_load_pending() {
            return None;
        }
        let plane = self.photo_plane()?;
        let reference = self.reference_plane(&plane);
        let loc = self.ui_locale();
        if plane.pixels.embedded_preview()
            || reference
                .as_ref()
                .is_some_and(|p| p.pixels.embedded_preview())
        {
            return Some(loc.pick("内嵌预览", "Embedded preview"));
        }
        let scale = self.photo_backing_scale();
        (!self.photos.upgrading
            && (!covers_view(&plane, scale) || reference.is_some_and(|p| !covers_view(&p, scale))))
        .then_some(loc.pick("预览分辨率", "Preview resolution"))
    }

    pub(super) fn sync_native_photo(&mut self, cx: &mut Context<Self>) {
        if self.playback_view().native_photo_rotation().is_none() {
            if let Some(frame) = &self.photos.current {
                // The first mpv still may not have populated its swapchain yet.
                // Stop the stream immediately, but keep its final plane under the
                // loading cover until the new still loads or fails. Animated
                // frames never enter the still cache. Privacy clears immediately.
                if frame.animated
                    && self.photos.reusable
                    && self.playback_view().photo_decode_pending()
                    && !self.settings().privacy_mode
                {
                    self.photos.animation = None;
                    return;
                }
                self.photos.clear_viewer();
                if let Some(video) = self.active().video.borrow_mut().as_mut() {
                    video.set_photos(&[]);
                }
            }
            return;
        }
        let Some(plane) = self.photo_plane() else {
            return;
        };
        let reference = self.reference_plane(&plane);
        let presented =
            self.active()
                .video
                .borrow_mut()
                .as_mut()
                .is_some_and(|v| match &reference {
                    Some(pin) => v.set_photos(&[pin.clone(), plane.clone()]),
                    None => v.set_photos(std::slice::from_ref(&plane)),
                });
        if self.media_load_pending() || self.photo_open_failed() {
            return;
        }
        if !presented {
            // Stop producing distinct frames for a rejected surface. Otherwise
            // each could trigger another attempted fallback to mpv.
            self.photos.animation = None;
            // Recovery can itself fail (for instance, the file was removed).
            // Never let a failed open schedule itself again for the same pixels.
            let rejected = Arc::downgrade(&plane.pixels);
            if self
                .photos
                .rejected
                .as_ref()
                .is_none_or(|p| !Weak::ptr_eq(p, &rejected))
            {
                self.photos.rejected = Some(rejected);
                self.fallback_photo_to_mpv(cx);
            }
            return;
        }
        // A failed photo may have covered this stream until history was
        // cleared. A parked frame resumes only when its viewer is visible.
        self.schedule_next_frame(cx);
        if self.photos.upgrading {
            return;
        }
        let scale = self.photo_backing_scale();
        let edge = desired_edge(&plane, scale);
        let Some(frame) = self.photos.current.as_ref() else {
            return;
        };
        let (frame, edge, pinned) = if frame.pixels.preview.is_none()
            && needs_upgrade(edge, frame.edge(), &mut self.photos.requested)
        {
            (frame, edge, false)
        } else if let (Some(pin), Some(left)) = (&mut self.photos.reference, &reference) {
            let edge = desired_edge(left, scale);
            if pin.frame.pixels.preview.is_some()
                || !needs_upgrade(edge, pin.frame.edge(), &mut pin.requested)
            {
                return;
            }
            (&pin.frame, edge, true)
        } else {
            return;
        };
        let (path, version, source) = (
            frame.path.clone(),
            frame.version.clone(),
            frame.pixels.source,
        );
        if platform::photo_forecast_bytes(edge, Some(source)) >= DEFAULT_PHOTO_CACHE_BYTES {
            // Neighbours must yield to a large foreground request, even before
            // its new pixel allocation is reflected in the cache planner.
            self.photos.evicted += self.photos.cached.len() as u64;
            self.photos.cached.clear();
        }
        let generation = self.playback().load_generation();
        let scope = self.photos.scope.clone();
        let upgrade_token = self.photos.begin_upgrade();
        cx.spawn(async move |this, cx| {
            let worker = scope.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    worker
                        .decode(path, edge, Some(&version), Some(source))
                        .await
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                // A foreground install can start another upgrade on the same
                // decode scope before this worker returns. Complete only the
                // request that captured this token, so an old generation cannot
                // clear the newer request's in-flight marker.
                let generation_current = generation == this.playback().load_generation();
                let upgrade_current = this.photos.complete_upgrade(upgrade_token);
                if upgrade_current && !generation_current {
                    this.photos.reset_upgrade_request(pinned);
                }
                if !scope.live() || !generation_current || !upgrade_current {
                    this.photos.discarded += 1;
                    return;
                }
                let slot = if pinned {
                    this.photos.reference.as_mut().map(|pin| &mut pin.frame)
                } else {
                    this.photos.current.as_mut()
                };
                if let (Some(sharper), Some(cur)) = (result, slot)
                    && cur.path == sharper.path
                    && cur.version == sharper.version
                    && cur.edge() < sharper.edge()
                {
                    *cur = sharper;
                }
                this.sync_native_photo(cx);
                this.trim_photo_cache();
                this.notify_ui(cx);
            });
        })
        .detach();
    }

    fn trim_photo_cache(&mut self) -> Vec<PathBuf> {
        let plan = self.catalog().photo_prefetch_plan(
            self.photos.direction,
            DEFAULT_PHOTO_CACHE_BYTES,
            &self.photos.cached_entries(),
        );
        let old_len = self.photos.cached.len();
        self.photos.cached.retain(|f| {
            !plan.evict.contains(&f.path) && plan.targets.iter().any(|slot| slot.path == f.path)
        });
        self.photos.evicted += (old_len - self.photos.cached.len()) as u64;
        if self.settings().privacy_mode
            || !self.photos.reusable
            || self.app.selected_photo_index().is_none()
            || self
                .photos
                .current
                .as_ref()
                .is_none_or(|f| f.animated || f.pixels.bytes >= DEFAULT_PHOTO_CACHE_BYTES)
        {
            return vec![];
        }
        plan.targets
            .into_iter()
            .filter(|slot| {
                self.photos
                    .reference
                    .as_ref()
                    .is_none_or(|pin| pin.frame.path != slot.path)
                    && slot.role != PhotoPrefetchRole::Current
                    && !is_preview_format(&slot.path)
                    && !slot.already_cached
                    && !plan.evict.contains(&slot.path)
            })
            .map(|slot| slot.path)
            .collect()
    }

    pub(super) fn prefetch_photos(&mut self, cx: &mut Context<Self>) {
        let paths = self.trim_photo_cache();
        if paths.is_empty() {
            return;
        }
        let generation = self.playback().load_generation();
        let directory = self.catalog().dir_generation();
        let scope = self.photos.scope.clone();
        cx.spawn(async move |this, cx| {
            // Do not compete with the current image during repeated keypresses.
            cx.background_executor()
                .timer(Duration::from_millis(60))
                .await;
            for path in paths {
                if !scope.live() {
                    break;
                }
                let worker = scope.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move { worker.decode(path, PREVIEW, None, None).await })
                    .await;
                let Ok(true) = this.update(cx, |this, _| {
                    if !scope.live()
                        || generation != this.playback().load_generation()
                        || directory != this.catalog().dir_generation()
                        || this.settings().privacy_mode
                    {
                        this.photos.discarded += 1;
                        return false;
                    }
                    if let Some(frame) = result {
                        this.photos.cache_prefetched(frame);
                        this.trim_photo_cache();
                    }
                    true
                }) else {
                    break;
                };
            }
        })
        .detach();
    }
}

impl WindowShell {
    pub(super) fn photo_ready(&self) -> bool {
        let session = self.playback_view();
        session.kind() == Some(Kind::Photo)
            && !self.media_load_pending()
            && session.state().loaded
            && !self.photo_open_failed()
            && if session.native_photo_rotation().is_some() {
                self.photo_plane().is_some()
            } else {
                let (w, h) = session.state().video_size;
                w > 0 && h > 0
            }
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) fn photo_debug_fields(&self) -> String {
        use iris_core::photo::PhotoBackground;
        let session = self.playback_view();
        let ready = self.photo_ready();
        let committed = self.catalog().filmstrip_index();
        let index = (session.kind() == Some(Kind::Photo)
            && session.current().is_some_and(|p| {
                self.catalog()
                    .photo_paths()
                    .get(committed)
                    .is_some_and(|f| f == p)
            }))
        .then_some(committed);
        let selection = self.app.selected_photo_index();
        let native = session.native_photo_rotation().is_some();
        let frame = self.photos.current.as_ref().filter(|_| native);
        let stage = if self.media_load_pending() || session.photo_decode_pending() {
            "loading"
        } else if self.photo_open_failed() {
            "failed"
        } else if session.kind() != Some(Kind::Photo) {
            "idle"
        } else if let Some(frame) = frame {
            if frame.pixels.embedded_preview() {
                "preview"
            } else if frame.pixels.size == frame.pixels.source {
                "full"
            } else if self
                .photo_plane()
                .is_some_and(|p| covers_view(&p, self.photo_backing_scale()))
            {
                "fit"
            } else {
                "preview"
            }
        } else {
            "fallback"
        };
        let scalar = |n: Option<usize>| n.map_or_else(|| "null".into(), |v| v.to_string());
        let dims = |pair: Option<(u32, u32)>| {
            pair.map_or_else(|| "null".into(), |(w, h)| format!("[{w},{h}]"))
        };
        let bytes: u64 = self
            .photos
            .cached
            .iter()
            .chain(frame)
            .chain(
                self.photos
                    .reference
                    .iter()
                    .map(|r| &r.frame)
                    .filter(|pin| frame.is_none_or(|cur| !Arc::ptr_eq(&pin.pixels, &cur.pixels))),
            )
            .map(|f| f.pixels.bytes)
            .sum();
        format!(
            concat!(
                "\"photo_viewport_scene\":{},\"photo_generation\":{},\"photo_open_failed\":{},",
                "\"photo_target_index\":{},\"photo_committed_index\":{},",
                "\"photo_ready_index\":{},\"photo_native\":{},\"photo_stage\":\"{}\",",
                "\"photo_background\":\"{}\",",
                "\"photo_upgrading\":{},\"photo_source_size\":{},\"photo_output_size\":{},",
                "\"photo_cache_bytes\":{},\"photo_cache_hits\":{},\"photo_cache_misses\":{},",
                "\"photo_comparing\":{},\"photo_keep_view\":{},\"photo_peek\":{},",
                "\"photo_view\":[{},{},{}],\"photo_reference_size\":{},",
                "\"photo_embedded_preview\":{},",
                "\"photo_animated\":{},\"photo_animation_paused\":{},\"photo_animation_frame\":{},",
                "\"photo_cancelled\":{},\"photo_discarded\":{},\"photo_evicted\":{}"
            ),
            self.chrome.render.viewport_scene.get().map_or_else(
                || "null".to_owned(),
                |(generation, exposed)| format!("[{generation},{exposed}]"),
            ),
            self.playback().load_generation(),
            self.photo_open_failed(),
            scalar(selection),
            scalar(index),
            scalar(index.filter(|_| ready)),
            native,
            stage,
            match session.photo_background() {
                PhotoBackground::Dark => "dark",
                PhotoBackground::Light => "light",
                PhotoBackground::Checker => "checker",
            },
            self.photos.upgrading,
            dims(frame.map(|f| f.pixels.source)),
            dims(frame.map(|f| f.pixels.size)),
            bytes,
            self.photos.hits,
            self.photos.misses,
            self.photos.comparing(),
            self.photos.keep_view,
            self.photos.peek.is_some(),
            self.active().image.zoom,
            self.active().image.pan[0],
            self.active().image.pan[1],
            dims(
                self.photos
                    .reference
                    .as_ref()
                    .map(|pin| pin.frame.pixels.size)
            ),
            frame.is_some_and(|f| f.pixels.embedded_preview()),
            self.photo_animated(),
            self.photo_animation_paused(),
            self.photos.animation.as_ref().map_or(0, |a| a.shown),
            self.photos.cancelled,
            self.photos.discarded,
            self.photos.evicted
        )
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod viewer_state_tests {
    use super::NativePhotos;
    use iris_core::geometry::ImageView;

    #[test]
    fn clear_viewer_resets_all_viewer_scoped_fields() {
        let mut photos = NativePhotos::default();
        photos.keep_view = true;
        photos.peek = Some(("z".into(), ImageView::default()));
        photos.direction = -1;
        photos.reusable = true;
        photos.requested = 2048;
        photos.upgrading = true;
        let bg = crate::video::photo_background_pixels(iris_core::photo::PhotoBackground::Dark)
            .ok()
            .flatten();
        photos.background = bg.clone();
        if let Some(px) = &bg {
            photos.rejected = Some(std::sync::Arc::downgrade(px));
        }

        photos.clear_viewer();

        assert!(photos.current.is_none());
        assert!(photos.animation.is_none());
        assert!(photos.reference.is_none());
        assert!(!photos.keep_view);
        assert!(photos.peek.is_none());
        assert!(photos.rejected.is_none());
        assert_eq!(photos.direction, 0);
        assert!(!photos.reusable);
        assert_eq!(photos.requested, 0);
        assert!(!photos.upgrading);
        // Backdrop texture is a window-level preference cache, not viewer-scoped media state.
        assert_eq!(photos.background.is_some(), bg.is_some());
    }
}
