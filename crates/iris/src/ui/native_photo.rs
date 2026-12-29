//! Native photos and animations stay below GPUI. All filesystem checks and decoding run on
//! the background executor. Only the playback generation can commit an open.
mod animation;
pub(super) use animation::Decoded;

use crate::ui::strings::feedback;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use futures::lock::{Mutex, OwnedMutexGuard};
use gpui::Context;
use iris_app::catalog::{CachedPhotoEntry, DEFAULT_PHOTO_CACHE_BYTES, PhotoPrefetchRole};
use iris_core::geometry::{ImageView, OrientationTransform, PhotoViewportTransform, RectF64};
use iris_core::library::Kind;
use iris_core::media_uri::MediaUri;
use iris_core::player::Prepared;

use super::WindowShell;
use super::photo_controls::{PhotoPeek, Reference};
use super::state::ThumbnailResult;
use crate::platform::{self, PhotoPixels};
use crate::video::PhotoPlane;
use iris_core::photo::{FileVersion, is_preview_format};

const PREVIEW: u32 = 1024;

fn backing_version(uri: &MediaUri) -> Option<FileVersion> {
    match uri {
        MediaUri::Local(path) => FileVersion::read(path),
        MediaUri::Archive { archive, .. } => FileVersion::read_archive(archive),
        MediaUri::HttpUrl(_) | MediaUri::Plugin { .. } => None,
    }
}

// A replacement during decode is not a failure of the new file. Retry its
// version once, keeping the worker slot bounded even during continuous edits.
pub(super) fn decode_thumbnail(
    uri: &MediaUri,
    cached: Option<ThumbnailResult>,
    mut decode: impl FnMut(Option<&FileVersion>) -> Option<Arc<gpui::RenderImage>>,
) -> ThumbnailResult {
    let mut version = backing_version(uri);
    if let Some((previous, image)) = cached
        && previous == version
    {
        return (version, image);
    }
    for _ in 0..2 {
        let image = decode(version.as_ref());
        let current = backing_version(uri);
        if current == version {
            return (version, image);
        }
        version = current;
    }
    // Neither attempt decoded the latest version. Do not cache a failure
    // against it, or refocusing would skip that version indefinitely.
    (None, None)
}

fn uri_is_preview_format(uri: &MediaUri) -> bool {
    match uri {
        MediaUri::Local(path) => is_preview_format(path),
        MediaUri::Archive { entry, .. } => is_preview_format(Path::new(entry)),
        MediaUri::HttpUrl(_) | MediaUri::Plugin { .. } => false,
    }
}

#[derive(Clone)]
pub(super) struct Frame {
    uri: MediaUri,
    version: Option<FileVersion>,
    pixels: Arc<PhotoPixels>,
    animated: bool,
}

impl Frame {
    pub(super) fn select(&self, item: &mut Prepared) -> bool {
        item.target_uri().as_ref() == Some(&self.uri)
            && item.photo_version() == self.version.as_ref()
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

    // A prepared entry may have waited behind another decode while the file changed.
    fn accepts(&self, uri: &MediaUri, version: Option<&FileVersion>) -> bool {
        version.is_none_or(|v| backing_version(uri).as_ref() == Some(v)) && self.live()
    }

    async fn decode_uri(
        &self,
        uri: MediaUri,
        edge: u32,
        expected: Option<&FileVersion>,
        source: Option<(u32, u32)>,
    ) -> Option<Frame> {
        let _guard = self.lock.lock().await;
        if !self.live() {
            return None;
        }
        let version = backing_version(&uri);
        if expected.is_some_and(|v| version.as_ref() != Some(v)) {
            return None;
        }
        self.decode_pixels(uri, edge, version, source)
    }

    // Only a versioned surface can be reused by PhotoRequest. In particular,
    // never start an uncacheable SMB archive read while holding the codec lock.
    fn prefetch_locked(&self, uri: MediaUri, _permit: OwnedMutexGuard<()>) -> Option<Frame> {
        if !self.live() {
            return None;
        }
        let version = backing_version(&uri)?;
        self.decode_pixels(uri, PREVIEW, Some(version), None)
    }

    fn decode_pixels(
        &self,
        uri: MediaUri,
        edge: u32,
        version: Option<FileVersion>,
        source: Option<(u32, u32)>,
    ) -> Option<Frame> {
        if !self.live() {
            return None;
        }
        let pixels = match &uri {
            MediaUri::Local(path) if is_preview_format(path) => {
                platform::decode_preview(path, version.as_ref()?, &self.cancelled)?
            }
            MediaUri::Local(path) if version.is_some() => {
                platform::decode_photo(path, edge, source)?
            }
            MediaUri::Archive { archive, entry } if !is_preview_format(Path::new(entry)) => {
                let bytes = iris_core::archive::read_entry_bytes(
                    archive,
                    entry,
                    iris_core::archive::MAX_PHOTO_ENTRY_BYTES,
                    version.as_ref(),
                )
                .ok()?;
                if !self.live() {
                    return None;
                }
                platform::decode_photo_bytes(&bytes, edge, source)?
            }
            _ => return None,
        };
        if !self.accepts(&uri, version.as_ref()) {
            return None;
        }
        Some(Frame {
            animated: false,
            uri,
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
        let uri = prepared.target_uri()?;
        let version = prepared.photo_version();
        if let Some(hit) = self.cached
            && hit.uri == uri
            && version.is_some()
            && hit.version.as_ref() == version
            && self.scope.accepts(&uri, version)
        {
            return Some((hit, true));
        }
        if let Some(bytes) = prepared.archive_photo_bytes() {
            if uri_is_preview_format(&uri) {
                return None;
            }
            let _guard = self.scope.lock.lock().await;
            if !self.scope.live() {
                return None;
            }
            let pixels = platform::decode_photo_bytes(bytes, PREVIEW, None)?;
            if !self.scope.accepts(&uri, version) {
                return None;
            }
            return Some((
                Frame {
                    animated: false,
                    uri,
                    version: version.cloned(),
                    pixels,
                },
                false,
            ));
        }
        self.scope
            .decode_uri(uri, PREVIEW, version, None)
            .await
            .map(|f| (f, false))
    }
}

struct ActivePhoto {
    frame: Frame,
    animation: Option<animation::Animation>,
    requested: u32,
    rejected: Option<Weak<PhotoPixels>>,
}

impl ActivePhoto {
    fn new(frame: Frame) -> Self {
        Self {
            frame,
            animation: None,
            requested: 0,
            rejected: None,
        }
    }
}

#[derive(Default)]
enum CompareState {
    #[default]
    Inactive,
    /// Comparison pinned from photo A while target photo B is loading on `generation`.
    Pending {
        generation: u64,
        reference: Reference,
    },
    /// Active side-by-side comparison showing pinned photo A beside active photo B.
    Active(Reference),
}

impl CompareState {
    fn reference(&self) -> Option<&Reference> {
        match self {
            Self::Active(pin) => Some(pin),
            Self::Inactive | Self::Pending { .. } => None,
        }
    }

    fn reference_mut(&mut self) -> Option<&mut Reference> {
        match self {
            Self::Active(pin) => Some(pin),
            Self::Inactive | Self::Pending { .. } => None,
        }
    }

    fn is_active(&self) -> bool {
        matches!(self, Self::Active(_))
    }

    fn is_active_or_pending(&self) -> bool {
        !matches!(self, Self::Inactive)
    }

    fn has_pending(&self, generation: u64) -> bool {
        matches!(self, Self::Pending { generation: g, .. } if *g == generation)
    }
}

#[derive(Default)]
struct UpgradeState {
    // Identity of the current high-resolution upgrade. A foreground install
    // can retire an older worker while its decode is still running, and that
    // worker must not clear a newer request's in-flight marker.
    token: u64,
    in_flight: bool,
}

impl UpgradeState {
    fn invalidate(&mut self) {
        self.token = self.token.wrapping_add(1);
        self.in_flight = false;
    }

    fn begin(&mut self) -> u64 {
        self.token = self.token.wrapping_add(1);
        self.in_flight = true;
        self.token
    }

    fn complete(&mut self, token: u64) -> bool {
        if self.token != token {
            return false;
        }
        self.in_flight = false;
        true
    }
}

#[derive(Default)]
struct StillCache {
    frames: VecDeque<Frame>,
    // The displayed image survives clearing history, but must never become
    // a cache entry or reference in a later privacy epoch.
    reusable: bool,
    hits: u64,
    misses: u64,
    cancelled: u64,
    discarded: u64,
    evicted: u64,
}

impl StillCache {
    fn evict_all(&mut self) {
        self.evicted += self.frames.len() as u64;
        self.frames.clear();
    }
}

#[derive(Default)]
pub(super) struct NativePhotos {
    /// Window-level backdrop cache derived from `photo_background` (survives `clear_viewer()`).
    pub(super) background: Option<Arc<PhotoPixels>>,
    /// Album-level view preservation across Native <-> mpv-fallback photo turns.
    pub(super) keep_view: bool,
    /// Album-level prefetch direction preserved across Native <-> mpv-fallback photo turns.
    pub(super) direction: isize,
    peek: Option<PhotoPeek>,
    active: Option<ActivePhoto>,
    compare: CompareState,
    upgrade: UpgradeState,
    cache: StillCache,
    scope: DecodeScope,
}

impl Drop for NativePhotos {
    fn drop(&mut self) {
        self.scope.cancel();
    }
}

impl NativePhotos {
    pub(super) fn is_reusable(&self) -> bool {
        self.cache.reusable
    }

    pub(super) fn set_reusable(&mut self, reusable: bool) {
        self.cache.reusable = reusable;
    }

    pub(super) fn has_active(&self) -> bool {
        self.active.is_some()
    }

    /// Shared per-window codec serialization mutex so background trash operations can wait
    /// for any in-flight native/animation decode to release its OS file handle first.
    pub(super) fn decode_lock(&self) -> Arc<Mutex<()>> {
        Arc::clone(&self.scope.lock)
    }

    /// Evicts a trashed photo from the active slot, comparison reference, and neighbor cache
    /// so it can never be re-cached when advancing to the next photo. Returns `true` when an
    /// active foreground or comparison plane was dropped and the GPU surface should be synced.
    pub(super) fn evict_trashed_path(&mut self, path: &Path) -> bool {
        let uri = MediaUri::from(path);
        let matches =
            |frame_uri: &MediaUri| *frame_uri == uri || frame_uri.as_local_path() == Some(path);
        self.cache.frames.retain(|f| !matches(&f.uri));
        let mut cleared_plane = false;
        if self
            .compare
            .reference()
            .is_some_and(|pin| matches(&pin.frame.uri))
        {
            self.compare = CompareState::Inactive;
            cleared_plane = true;
        }
        if let CompareState::Pending { reference, .. } = &self.compare
            && matches(&reference.frame.uri)
        {
            self.compare = CompareState::Inactive;
        }
        if self
            .active
            .as_ref()
            .is_some_and(|active| matches(&active.frame.uri))
        {
            self.active = None;
            self.upgrade.invalidate();
            cleared_plane = true;
        }
        cleared_plane
    }

    fn current_frame(&self) -> Option<&Frame> {
        self.active.as_ref().map(|a| &a.frame)
    }

    fn animation(&self) -> Option<&animation::Animation> {
        self.active.as_ref().and_then(|a| a.animation.as_ref())
    }

    fn animation_mut(&mut self) -> Option<&mut animation::Animation> {
        self.active.as_mut().and_then(|a| a.animation.as_mut())
    }

    fn set_animation(&mut self, animation: Option<animation::Animation>) {
        if let Some(active) = &mut self.active {
            active.animation = animation;
        }
    }

    pub(super) fn stop_animation(&mut self) {
        self.set_animation(None);
    }

    pub(super) fn pause_animation_timer(&mut self) {
        if let Some(animation) = self.animation_mut() {
            animation.pause_timer();
        }
    }

    fn replace_active_pixels(&mut self, pixels: Arc<PhotoPixels>) -> bool {
        let Some(active) = &mut self.active else {
            return false;
        };
        active.frame.pixels = pixels;
        true
    }

    pub(super) fn peek_key(&self) -> Option<&iris_core::keymap::HeldKey> {
        self.peek.as_ref().map(|peek| &peek.key)
    }

    pub(super) fn set_peek(&mut self, peek: PhotoPeek) {
        self.peek = Some(peek);
    }

    pub(super) fn discard_peek(&mut self) {
        self.peek = None;
    }

    pub(super) fn take_peek_if(&mut self, key: Option<&str>) -> Option<PhotoPeek> {
        self.peek
            .take_if(|peek| key.is_none_or(|released| peek.key.matches_key_up(released)))
    }

    pub(super) fn reconcile_peek(
        &mut self,
        current: ImageView,
        orientation: OrientationTransform,
        viewport_snapshot: ([f64; 2], f64),
    ) {
        if let Some(peek) = &mut self.peek
            && !peek.reconcile(current, orientation, viewport_snapshot)
        {
            self.peek = None;
        }
    }

    pub(super) fn pin(&self, orientation: Option<OrientationTransform>) -> Option<Reference> {
        let frame = self.current_frame()?;
        if frame.animated {
            return None;
        }
        Some(Reference {
            frame: frame.clone(),
            orientation: orientation?,
            requested: 0,
        })
    }

    pub(super) fn stage_compare(&mut self, generation: u64, reference: Reference) {
        self.compare = CompareState::Pending {
            generation,
            reference,
        };
    }

    pub(super) fn clear_pending_compare(&mut self) {
        if matches!(self.compare, CompareState::Pending { .. }) {
            self.compare = CompareState::Inactive;
        }
    }

    pub(super) fn exit_compare(&mut self) -> bool {
        let was = self.compare.is_active_or_pending();
        self.compare = CompareState::Inactive;
        was
    }

    pub(super) fn comparing(&self) -> bool {
        self.compare.is_active()
    }

    pub(super) fn comparing_or_pending(&self) -> bool {
        self.compare.is_active_or_pending()
    }

    pub(super) fn has_pending_compare(&self, generation: u64) -> bool {
        self.compare.has_pending(generation)
    }

    pub(super) fn output_size(&self) -> Option<(i64, i64)> {
        self.current_frame()
            .map(|f| (f.pixels.size.0.into(), f.pixels.size.1.into()))
    }

    fn compare_labels_for(&self, current_uri: Option<&MediaUri>) -> Option<[String; 2]> {
        let active = self.current_frame()?;
        if current_uri != Some(&active.uri) {
            return None;
        }
        let name = |frame: &Frame| {
            let label = frame.uri.display_name();
            (!label.is_empty()).then(|| label.replace(['\r', '\n', '\t'], " "))
        };
        Some([name(&self.compare.reference()?.frame)?, name(active)?])
    }

    // Cancel pending opens, upgrades and prefetches. The foreground stream
    // still owns the displayed frame until a replacement actually commits.
    pub(super) fn cancel(&mut self) {
        self.clear_pending_compare();
        if let Some(pin) = self.compare.reference_mut() {
            pin.requested = 0;
        }
        if self.scope.cancel() {
            self.cache.cancelled += 1;
        }
        self.upgrade.invalidate();
        if let Some(active) = &mut self.active {
            active.requested = 0;
        }
    }

    /// Releases the native GPU foreground plane when transitioning to an
    /// mpv-fallback photo (HDR/ICC/remote/GPU-rejected) inside a photo session.
    /// Always exits comparison, cancels upgrades, and drops the active native
    /// plane while preserving album-scoped `keep_view`, `direction`, `reusable`,
    /// and cached neighbour stills.
    ///
    /// Returns `true` if a native foreground plane was cleared (so the caller
    /// should call `video.set_photos(&[])`).
    pub(super) fn release_active_for_fallback(&mut self, current_uri: Option<&MediaUri>) -> bool {
        self.compare = CompareState::Inactive;
        self.upgrade.invalidate();
        let Some(old) = self.active.take() else {
            return false;
        };
        if self.cache.reusable
            && !old.frame.animated
            && current_uri
                .is_some_and(|cur| cur != &old.frame.uri && cur.same_photo_album(&old.frame.uri))
        {
            self.cache.frames.retain(|f| f.uri != old.frame.uri);
            self.cache.frames.push_back(old.frame);
        }
        true
    }

    /// A viewport update still sees the previous media while LocalOpen owns
    /// the next decode. Only a settled non-photo transition ends the viewer.
    /// Return whether the renderer has an old plane to remove.
    fn sync_non_photo(&mut self, local_open_pending: bool) -> bool {
        if local_open_pending {
            return false;
        }
        let had_surface = self.has_active();
        self.clear_viewer();
        had_surface
    }

    /// Resets all viewer-scoped photo state (current frame, animation, comparison pin,
    /// peek zoom snapshot, rejection marker, navigation direction, and cached/in-flight
    /// decodes). Leaves `background` and `keep_view` untouched because both are persisted
    /// global user preferences.
    pub(super) fn clear_viewer(&mut self) {
        self.active = None;
        self.peek = None;
        self.direction = 0;
        self.clear_history();
    }

    pub(super) fn clear_history(&mut self) {
        self.compare = CompareState::Inactive;
        self.cache.reusable = false;
        self.cancel();
        self.cache.evict_all();
    }

    pub(super) fn request(&self, uri: &MediaUri) -> PhotoRequest {
        // Windows canonicalize() may have supplied a verbatim prefix that
        // prepare() removes. Use the catalog's I/O-free URI rules for lookup,
        // retaining literal and long paths. The worker still checks FileVersion.
        let normalized = match uri {
            MediaUri::Local(path) => MediaUri::from(path.as_path()),
            other => other.clone(),
        };
        let cached = self
            .cache
            .frames
            .iter()
            .chain(self.current_frame())
            .chain(self.compare.reference().map(|pin| &pin.frame))
            .find(|f| self.cache.reusable && !f.animated && f.uri == normalized)
            .cloned();
        PhotoRequest {
            cached,
            scope: self.scope.clone(),
        }
    }

    #[cfg(test)]
    pub(super) fn install(&mut self, decoded: (Frame, bool), reusable: bool) {
        self.install_for_generation(decoded, reusable, None);
    }

    pub(super) fn install_for_generation(
        &mut self,
        (frame, hit): (Frame, bool),
        reusable: bool,
        generation: Option<u64>,
    ) {
        self.upgrade.invalidate();
        if hit {
            self.cache.hits += 1;
        } else {
            self.cache.misses += 1;
        }
        let allow_compare = reusable && self.cache.reusable;
        self.compare = match std::mem::take(&mut self.compare) {
            CompareState::Inactive => CompareState::Inactive,
            CompareState::Pending {
                generation: pending_gen,
                reference,
            } if allow_compare
                && generation == Some(pending_gen)
                && reference.frame.uri != frame.uri
                && reference.frame.uri.same_photo_album(&frame.uri) =>
            {
                CompareState::Active(reference)
            }
            CompareState::Active(reference)
                if allow_compare && reference.frame.uri.same_photo_album(&frame.uri) =>
            {
                CompareState::Active(reference)
            }
            CompareState::Pending { .. } | CompareState::Active(_) => CompareState::Inactive,
        };
        self.cache.frames.retain(|f| f.uri != frame.uri);
        if let Some(old) = self.active.take()
            && reusable
            && self.cache.reusable
            && !old.frame.animated
            && old.frame.uri != frame.uri
            && self
                .compare
                .reference()
                .is_none_or(|pin| pin.frame.uri != old.frame.uri)
        {
            self.cache.frames.push_back(old.frame);
        }
        self.active = Some(ActivePhoto::new(frame));
        self.cache.reusable = reusable;
    }

    fn begin_upgrade(&mut self) -> u64 {
        self.upgrade.begin()
    }

    fn complete_upgrade(&mut self, token: u64) -> bool {
        self.upgrade.complete(token)
    }

    fn reset_upgrade_request(&mut self, pinned: bool) {
        // A generation fence discarded this request before it could publish
        // pixels. Let the next sync issue a fresh decode instead of treating
        // the old edge as an already-completed request. The comparison pane
        // owns a separate request marker from the current frame.
        if pinned {
            if let Some(reference) = self.compare.reference_mut() {
                reference.requested = 0;
            }
        } else if let Some(active) = &mut self.active {
            active.requested = 0;
        }
    }

    fn cached_entries(&self) -> Vec<CachedPhotoEntry> {
        self.cache
            .frames
            .iter()
            .chain(self.current_frame())
            .enumerate()
            .map(|(index, f)| CachedPhotoEntry {
                uri: f.uri.clone(),
                bytes: f.pixels.bytes,
                last_used_seq: index as u64,
            })
            .collect()
    }

    /// Commit one completed neighbour decode without allowing a navigation
    /// race to retain the same URI twice. A URI that became the visible
    /// frame or comparison reference no longer belongs in the neighbour cache.
    fn cache_prefetched(&mut self, frame: Frame) {
        self.cache.frames.retain(|old| old.uri != frame.uri);
        if self
            .current_frame()
            .is_some_and(|current| current.uri == frame.uri)
            || self
                .compare
                .reference()
                .is_some_and(|reference| reference.frame.uri == frame.uri)
        {
            return;
        }
        self.cache.frames.push_back(frame);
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
    pub(super) fn photo_orientation_transform(&self) -> OrientationTransform {
        let session = self.playback_view();
        let rotate_cw = session.native_photo_rotation().unwrap_or(0);
        let (h, v) = session.display_flips();
        let swapped = rotate_cw % 180 == 90;
        OrientationTransform {
            rotate_cw,
            hflip: if swapped { v } else { h },
            vflip: if swapped { h } else { v },
        }
        .normalized()
    }

    fn current_native_frame(&self) -> Option<&Frame> {
        let session = self.playback_view();
        session.native_photo_rotation()?;
        self.photos
            .current_frame()
            .filter(|frame| match session.current() {
                Some(path) => frame.uri.as_local_path() == Some(path),
                None => session.current_media_uri().as_ref() == Some(&frame.uri),
            })
    }

    pub(super) fn photo_comparing_active(&self) -> bool {
        self.photos.comparing() && self.current_native_frame().is_some()
    }

    pub(super) fn photo_compare_labels(&self) -> Option<[String; 2]> {
        self.photos.compare.reference()?;
        let session = self.playback_view();
        session.native_photo_rotation()?;
        let cur = session.current_media_uri();
        self.photos.compare_labels_for(cur.as_ref())
    }

    pub(super) fn photo_plane(&self) -> Option<PhotoPlane> {
        let frame = self.current_native_frame()?;
        let clip = self
            .active()
            .probe
            .get()
            .rect?
            .image_clip(self.photos.comparing());
        (!clip.is_empty()).then(|| {
            frame.plane(
                clip,
                self.active().image,
                self.photo_orientation_transform(),
                self.photos.background.clone(),
            )
        })
    }

    fn reference_plane(&self, active: &PhotoPlane) -> Option<PhotoPlane> {
        let pin = self.photos.compare.reference()?;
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
        (!self.photos.upgrade.in_flight
            && (!covers_view(&plane, scale) || reference.is_some_and(|p| !covers_view(&p, scale))))
        .then_some(loc.pick("预览分辨率", "Preview resolution"))
    }

    pub(super) fn sync_native_photo(&mut self, cx: &mut Context<Self>) {
        if self.catalog_ui.gallery.is_mounted_or_viewing() && !self.can_open_gallery() {
            self.catalog_ui.gallery.reset();
        }
        if self.playback_view().native_photo_rotation().is_none() {
            let (is_photo_session, current_uri, decode_pending) = {
                let session = self.playback_view();
                (
                    session.kind() == Some(Kind::Photo) || self.photo_open_failed(),
                    session.current_media_uri(),
                    session.photo_decode_pending(),
                )
            };
            if !is_photo_session {
                // Leaving photo playback for Video, Audio, or Stopped resets all
                // viewer-scoped photo state even when the previous photo used mpv
                // fallback (`active == None`).
                let opening = self.playback().pending_uri().is_some();
                if self.photos.sync_non_photo(opening)
                    && let Some(video) = self.active().video.borrow_mut().as_mut()
                {
                    video.set_photos(&[]);
                }
                return;
            }
            // Still inside a photo session (mpv-fallback or failed photo):
            // always exit comparison, and preserve album-scoped `keep_view`,
            // `direction`, `reusable`, and `cached` stills.
            let was_comparing = self.photos.exit_compare();
            let hold_animated_under_cover = !was_comparing
                && self.photos.current_frame().is_some_and(|f| f.animated)
                && self.photos.is_reusable()
                && decode_pending
                && !self.settings().privacy_mode;
            if hold_animated_under_cover {
                self.photos.stop_animation();
                return;
            }
            if self
                .photos
                .release_active_for_fallback(current_uri.as_ref())
                && let Some(video) = self.active().video.borrow_mut().as_mut()
            {
                video.set_photos(&[]);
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
        if self.media_load_pending() || self.photo_surface_covered() {
            self.photos.pause_animation_timer();
            return;
        }
        if !presented {
            // Stop producing distinct frames for a rejected surface. Otherwise
            // each could trigger another attempted fallback to mpv.
            self.photos.stop_animation();
            // Recovery can itself fail (for instance, the file was removed).
            // Never let a failed open schedule itself again for the same pixels.
            let rejected = Arc::downgrade(&plane.pixels);
            let should_fallback = if let Some(active) = &mut self.photos.active
                && active
                    .rejected
                    .as_ref()
                    .is_none_or(|p| !Weak::ptr_eq(p, &rejected))
            {
                active.rejected = Some(rejected);
                true
            } else {
                false
            };
            if should_fallback {
                // Archive photos strictly remain in memory and never fall back to mpv temp files.
                if self
                    .photos
                    .current_frame()
                    .is_some_and(|f| f.uri.is_archive())
                {
                    self.show_media_toast(
                        feedback::archive_photo_failed(self.ui_locale()),
                        true,
                        cx,
                    );
                } else {
                    self.fallback_photo_to_mpv(cx);
                }
            }
            return;
        }
        // A failed photo, gallery, or hidden workbench may have covered this
        // stream. A parked frame resumes only when its viewer is visible.
        self.schedule_next_frame(cx);
        if self.photos.upgrade.in_flight {
            return;
        }
        let scale = self.photo_backing_scale();
        let edge = desired_edge(&plane, scale);
        let Some(active) = self.photos.active.as_mut() else {
            return;
        };
        let (frame, edge, pinned) = if active.frame.pixels.preview.is_none()
            && needs_upgrade(edge, active.frame.edge(), &mut active.requested)
        {
            (&active.frame, edge, false)
        } else if let (Some(pin), Some(left)) = (self.photos.compare.reference_mut(), &reference) {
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
        let (uri, version, source) = (
            frame.uri.clone(),
            frame.version.clone(),
            frame.pixels.source,
        );
        if platform::photo_forecast_bytes(edge, Some(source)) >= DEFAULT_PHOTO_CACHE_BYTES {
            // Neighbours must yield to a large foreground request, even before
            // its new pixel allocation is reflected in the cache planner.
            self.photos.cache.evict_all();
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
                        .decode_uri(uri, edge, version.as_ref(), Some(source))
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
                    this.photos.cache.discarded += 1;
                    // If `load_generation` advanced (e.g., a failed plugin resolve)
                    // without cancelling this scope, re-sync so a zoomed photo
                    // immediately schedules a fresh upgrade instead of staying blurry.
                    if upgrade_current && !generation_current && scope.live() {
                        this.sync_native_photo(cx);
                        this.notify_ui(cx);
                    }
                    return;
                }
                let slot = if pinned {
                    this.photos
                        .compare
                        .reference_mut()
                        .map(|pin| &mut pin.frame)
                } else {
                    this.photos.active.as_mut().map(|a| &mut a.frame)
                };
                if let (Some(sharper), Some(cur)) = (result, slot)
                    && cur.uri == sharper.uri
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

    fn can_prefetch_photos(&self) -> bool {
        !self.settings().privacy_mode
            && self.photos.is_reusable()
            && self
                .photos
                .current_frame()
                .is_some_and(|f| !f.animated && f.pixels.bytes < DEFAULT_PHOTO_CACHE_BYTES)
    }

    pub(super) fn trim_photo_cache(&mut self) -> Vec<MediaUri> {
        let plan = self.catalog().photo_prefetch_plan(
            self.photos.current_frame().map(|f| &f.uri),
            self.playback().photo_selection_uri().as_ref(),
            self.photos.direction,
            DEFAULT_PHOTO_CACHE_BYTES,
            &self.photos.cached_entries(),
        );
        let old_len = self.photos.cache.frames.len();
        self.photos.cache.frames.retain(|f| {
            !plan.evict.contains(&f.uri) && plan.targets.iter().any(|slot| slot.uri == f.uri)
        });
        self.photos.cache.evicted += (old_len - self.photos.cache.frames.len()) as u64;
        plan.targets
            .into_iter()
            .filter(|slot| {
                self.photos
                    .compare
                    .reference()
                    .is_none_or(|pin| pin.frame.uri != slot.uri)
                    && slot.role != PhotoPrefetchRole::Current
                    && !uri_is_preview_format(&slot.uri)
                    && !slot.already_cached
                    && !plan.evict.contains(&slot.uri)
            })
            .map(|slot| slot.uri)
            .collect()
    }

    pub(super) fn prefetch_photos(&mut self, cx: &mut Context<Self>) {
        if !self.photos.cache.frames.is_empty() {
            self.trim_photo_cache();
        }
        if !self.can_prefetch_photos() {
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
            let active = |window: &Self| {
                scope.live()
                    && generation == window.playback().load_generation()
                    && directory == window.catalog().dir_generation()
                    && window.can_prefetch_photos()
            };
            // Queue edits and searches can change the target during the timer
            // or while a foreground upgrade holds the codec lock.
            let mut previous = None;
            for _ in 0..2 {
                let permit = scope.lock.clone().lock_owned().await;
                let Ok(Some(uri)) = this.update(cx, |window, _| {
                    if !active(window) {
                        return None;
                    }
                    window
                        .trim_photo_cache()
                        .into_iter()
                        .find(|uri| Some(uri) != previous.as_ref())
                }) else {
                    break;
                };
                previous = Some(uri.clone());
                let worker = scope.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move { worker.prefetch_locked(uri, permit) })
                    .await;
                if let Some(frame) = result {
                    let _ = this.update(cx, |window, _| {
                        if active(window) && window.trim_photo_cache().contains(&frame.uri) {
                            window.photos.cache_prefetched(frame);
                            window.trim_photo_cache();
                        } else {
                            window.photos.cache.discarded += 1;
                        }
                    });
                }
            }
        })
        .detach();
    }
}

impl WindowShell {
    /// True when the viewport's photo surface is visually occluded or detached
    /// (failed-photo banner, open photo gallery, or hidden custom workbench page).
    pub(super) fn photo_surface_covered(&self) -> bool {
        self.photo_open_failed() || self.gallery_open() || self.active().is_hidden_for_workbench()
    }

    /// True when a loaded, non-failed photo has a valid decoded/presentable image
    /// surface (native plane or mpv dimensions).
    pub(super) fn photo_ready(&self) -> bool {
        let session = self.playback_view();
        session.kind() == Some(Kind::Photo)
            && !self.media_load_pending()
            && session.is_loaded()
            && !session.is_failed()
            && !self.photo_open_failed()
            && if session.native_photo_rotation().is_some() {
                self.photo_plane().is_some()
            } else {
                let (w, h) = session.state().video_size;
                w > 0 && h > 0
            }
    }

    /// Single source of truth for direct photo viewport interactivity (zoom,
    /// pinch, width-fit, peek, compare, clipboard copy).
    pub(super) fn photo_interactive(&self) -> bool {
        self.photo_ready() && !self.photo_surface_covered()
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) fn photo_debug_fields(&self) -> String {
        use iris_core::photo::PhotoBackground;
        let session = self.playback_view();
        let ready = self.photo_ready();
        let committed = self.catalog().filmstrip_index();
        let index = (session.kind() == Some(Kind::Photo)
            && session.current_media_uri().is_some_and(|uri| {
                self.catalog()
                    .photos_from(committed)
                    .next()
                    .is_some_and(|f| *f == uri)
            }))
        .then_some(committed);
        let selection = self.app.selected_photo_index();
        let native = session.native_photo_rotation().is_some();
        let frame = self.photos.current_frame().filter(|_| native);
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
            .cache
            .frames
            .iter()
            .chain(frame)
            .chain(
                self.photos
                    .compare
                    .reference()
                    .into_iter()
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
            self.photos.upgrade.in_flight,
            dims(frame.map(|f| f.pixels.source)),
            dims(frame.map(|f| f.pixels.size)),
            bytes,
            self.photos.cache.hits,
            self.photos.cache.misses,
            self.photo_comparing_active(),
            self.photos.keep_view,
            self.photos.peek_key().is_some(),
            self.active().image.zoom,
            self.active().image.pan[0],
            self.active().image.pan[1],
            dims(
                self.photos
                    .compare
                    .reference()
                    .map(|pin| pin.frame.pixels.size)
            ),
            frame.is_some_and(|f| f.pixels.embedded_preview()),
            self.photo_animated(),
            self.photo_animation_paused(),
            self.photos.animation().map_or(0, |a| a.shown),
            self.photos.cache.cancelled,
            self.photos.cache.discarded,
            self.photos.cache.evicted
        )
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod viewer_state_tests {
    use super::{ActivePhoto, Frame, NativePhotos};
    use crate::ui::photo_controls::PhotoPeek;
    use iris_core::geometry::ImageView;

    #[test]
    fn repaint_during_first_photo_open_does_not_revoke_its_decode() {
        let mut photos = NativePhotos::default();
        let uri = iris_core::media_uri::MediaUri::Local(std::path::PathBuf::from("first.png"));
        let request = photos.request(&uri);
        assert!(!photos.sync_non_photo(true));
        assert!(request.scope.live());
        assert_eq!(photos.cache.cancelled, 0);

        // A committed non-photo or an explicit history clear still revokes work.
        assert!(!photos.sync_non_photo(false));
        assert!(!request.scope.live());
        let next = photos.request(&uri);
        assert!(next.scope.live());
        photos.clear_history();
        assert!(!next.scope.live());
    }

    #[test]
    fn clear_viewer_resets_all_viewer_scoped_fields() {
        let mut photos = NativePhotos::default();
        photos.keep_view = true;
        photos.set_peek(PhotoPeek::test_stub("z", ImageView::default()));
        photos.direction = -1;
        photos.cache.reusable = true;
        photos.upgrade.in_flight = true;
        let bg = crate::video::photo_background_pixels(iris_core::photo::PhotoBackground::Dark)
            .ok()
            .flatten();
        photos.background = bg.clone();
        let px = crate::platform::photo_from_rgba(image::RgbaImage::new(1, 1)).unwrap();
        let sample = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/preview/plain.jxl");
        photos.active = Some(ActivePhoto {
            frame: Frame {
                uri: iris_core::media_uri::MediaUri::Local(std::path::PathBuf::from("a.png")),
                version: iris_core::photo::FileVersion::read(&sample),
                pixels: px.clone(),
                animated: false,
            },
            animation: None,
            requested: 2048,
            rejected: Some(std::sync::Arc::downgrade(&px)),
        });

        assert!(photos.sync_non_photo(false));

        assert!(photos.active.is_none());
        assert!(!photos.comparing());
        assert!(photos.peek_key().is_none());
        assert_eq!(photos.direction, 0);
        assert!(!photos.is_reusable());
        assert!(!photos.upgrade.in_flight);
        // Persisted global photo preferences survive viewer reset.
        assert!(photos.keep_view);
        assert_eq!(photos.background.is_some(), bg.is_some());
    }
}
