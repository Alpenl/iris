//! Native stills stay below GPUI. All filesystem checks and decoding run on
//! the background executor. Only the playback generation can commit an open.
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use futures::lock::Mutex;
use gpui::Context;
use iris_app::catalog::{CachedPhotoEntry, DEFAULT_PHOTO_CACHE_BYTES, PhotoPrefetchRole};
use iris_core::geometry::{ImageView, OrientationTransform, PhotoViewportTransform, RectF64};
use iris_core::library::{self, Kind};
use iris_core::player::Prepared;

use super::WindowShell;
use crate::platform::{self, PhotoPixels};
use crate::video::PhotoPlane;

const PREVIEW: u32 = 1024;

/// A path alone is not a cache key. Check before and after a decode and
/// before promoting a prefetched surface, including for a repeated filename.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileVersion {
    size: u64,
    modified: SystemTime,
    #[cfg(unix)]
    unix: (u64, u64, i64, i64),
    #[cfg(windows)]
    created: u64,
}

impl FileVersion {
    fn read(path: &Path) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt;
        if library::is_slow_network_path(path) || library::kind_of(path) != Some(Kind::Photo) {
            return None;
        }
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_file() || meta.len() == 0 {
            return None;
        }
        Some(Self {
            size: meta.len(),
            modified: meta.modified().ok()?,
            #[cfg(unix)]
            unix: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
            #[cfg(windows)]
            created: meta.creation_time(),
        })
    }
}

#[derive(Clone)]
pub(super) struct Frame {
    path: PathBuf,
    version: FileVersion,
    pixels: Arc<PhotoPixels>,
}

impl Frame {
    pub(super) fn select(&self, item: &mut Prepared) -> bool {
        item.target() == Some(self.path.as_path()) && item.select_native_photo(self.pixels.source)
    }

    fn edge(&self) -> u32 {
        self.pixels.size.0.max(self.pixels.size.1)
    }

    fn plane(
        &self,
        clip: RectF64,
        view: ImageView,
        orientation: OrientationTransform,
    ) -> PhotoPlane {
        let (w, h) = self.pixels.source;
        let mut rect = PhotoViewportTransform::new(view, orientation)
            .source_to_viewport_rect([clip.w, clip.h], [f64::from(w), f64::from(h)]);
        rect.x += clip.x;
        rect.y += clip.y;
        PhotoPlane {
            pixels: self.pixels.clone(),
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
    fn live(&self) -> bool {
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
    ) -> Option<Frame> {
        let _guard = self.lock.lock().await;
        if !self.live() {
            return None;
        }
        let version = FileVersion::read(&path)?;
        if expected.is_some_and(|v| *v != version) || !self.live() {
            return None;
        }
        let pixels = platform::decode_photo(&path, edge)?;
        if !self.live() || FileVersion::read(&path)? != version {
            return None;
        }
        Some(Frame {
            path,
            version,
            pixels,
        })
    }
}

pub(super) struct PhotoRequest {
    scope: DecodeScope,
    cached: Option<Frame>,
}

impl PhotoRequest {
    pub(super) async fn resolve(self, prepared: &Prepared) -> Option<(Frame, bool)> {
        if prepared.kind() != Some(Kind::Photo) || !self.scope.live() {
            return None;
        }
        let path = prepared.target()?;
        let version = FileVersion::read(path)?;
        if let Some(hit) = self.cached
            && hit.path == path
            && hit.version == version
        {
            return Some((hit, true));
        }
        self.scope
            .decode(path.into(), PREVIEW, Some(&version))
            .await
            .map(|f| (f, false))
    }
}

#[derive(Default)]
pub(super) struct NativePhotos {
    current: Option<Frame>,
    cached: VecDeque<Frame>,
    scope: DecodeScope,
    pub(super) direction: isize,
    requested: u32,
    upgrading: bool,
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
    pub(super) fn enabled() -> bool {
        std::env::var_os("IRIS_NATIVE_PHOTOS").is_some_and(|v| v == "1")
    }

    pub(super) fn cancel(&mut self) {
        if self.scope.cancel() {
            self.cancelled += 1;
        }
        self.upgrading = false;
        self.requested = 0;
    }

    pub(super) fn clear_history(&mut self) {
        self.cancel();
        self.evicted += self.cached.len() as u64;
        self.cached.clear();
    }

    pub(super) fn request(&self, path: &Path) -> PhotoRequest {
        let cached = self
            .cached
            .iter()
            .chain(self.current.iter())
            .find(|f| f.path == path)
            .cloned();
        PhotoRequest {
            cached,
            scope: self.scope.clone(),
        }
    }

    pub(super) fn install(&mut self, (frame, hit): (Frame, bool), private: bool) {
        if hit {
            self.hits += 1;
        } else {
            self.misses += 1;
        }
        self.cached.retain(|f| f.path != frame.path);
        if let Some(old) = self.current.take()
            && !private
            && old.path != frame.path
        {
            self.cached.push_back(old);
        }
        self.current = Some(frame);
        self.requested = 0;
        self.upgrading = false;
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
}

fn desired_edge(plane: &PhotoPlane, backing: f64) -> u32 {
    let source = plane.pixels.source;
    let edge = (plane.rect.w.max(plane.rect.h) * backing).ceil() as u32;
    (edge.saturating_add(127).min(8192) / 128 * 128).min(source.0.max(source.1))
}

impl WindowShell {
    fn photo_plane(&self) -> Option<PhotoPlane> {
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
        let clip = RectF64 { x: 0., y: 0., w, h };
        (!clip.is_empty()).then(|| frame.plane(clip, self.active().image, orientation))
    }

    pub(super) fn sync_native_photo(&mut self, cx: &mut Context<Self>) {
        if self.playback_view().native_photo_rotation().is_none() {
            if self.photos.current.take().is_some() {
                self.photos.clear_history();
                if let Some(video) = self.active().video.borrow_mut().as_mut() {
                    video.set_photos(&[]);
                }
            }
            return;
        }
        let Some(plane) = self.photo_plane() else {
            return;
        };
        let presented = self
            .active()
            .video
            .borrow_mut()
            .as_mut()
            .is_some_and(|v| v.set_photos(std::slice::from_ref(&plane)));
        if self.media_load_pending() {
            return;
        }
        if !presented {
            if let Some(path) = self.playback_view().current().map(Path::to_owned) {
                self.open_path_with_backend(&path, false, cx);
            }
            return;
        }
        let edge = desired_edge(&plane, self.photo_backing_scale());
        let Some(frame) = self.photos.current.as_ref() else {
            return;
        };
        if edge <= frame.edge() || edge <= self.photos.requested || self.photos.upgrading {
            return;
        }
        let (path, version) = (frame.path.clone(), frame.version.clone());
        let generation = self.playback().load_generation();
        let scope = self.photos.scope.clone();
        self.photos.requested = edge;
        self.photos.upgrading = true;
        cx.spawn(async move |this, cx| {
            let worker = scope.clone();
            let result = cx
                .background_executor()
                .spawn(async move { worker.decode(path, edge, Some(&version)).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !scope.live() || generation != this.playback().load_generation() {
                    this.photos.discarded += 1;
                    return;
                }
                this.photos.upgrading = false;
                if let Some(sharper) = result
                    && this.photos.current.as_ref().is_some_and(|cur| {
                        cur.path == sharper.path
                            && cur.version == sharper.version
                            && cur.edge() < sharper.edge()
                    })
                {
                    this.photos.current = Some(sharper);
                    this.sync_native_photo(cx);
                    this.trim_photo_cache();
                }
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
            || self.app.selected_photo_index().is_none()
            || self
                .photos
                .current
                .as_ref()
                .is_none_or(|f| f.pixels.bytes >= DEFAULT_PHOTO_CACHE_BYTES)
        {
            return vec![];
        }
        plan.targets
            .into_iter()
            .filter(|slot| {
                slot.role != PhotoPrefetchRole::Current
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
                    .spawn(async move { worker.decode(path, PREVIEW, None).await })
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
                        this.photos.cached.push_back(frame);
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

#[cfg(any(debug_assertions, feature = "devtools"))]
impl WindowShell {
    pub(super) fn photo_ready(&self) -> bool {
        let session = self.playback_view();
        session.kind() == Some(Kind::Photo)
            && !self.media_load_pending()
            && session.state().loaded
            && !session.is_failed()
            && (session.native_photo_rotation().is_none() || self.photo_plane().is_some())
    }

    pub(super) fn photo_debug_fields(&self) -> String {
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
        } else if session.kind() != Some(Kind::Photo) {
            "idle"
        } else if session.is_failed() {
            "failed"
        } else if let Some(frame) = frame {
            if frame.pixels.size == frame.pixels.source {
                "full"
            } else if self
                .photo_plane()
                .is_some_and(|p| frame.edge() >= desired_edge(&p, self.photo_backing_scale()))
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
            .map(|f| f.pixels.bytes)
            .sum();
        format!(
            concat!(
                "\"photo_generation\":{},\"photo_target_index\":{},\"photo_committed_index\":{},",
                "\"photo_ready_index\":{},\"photo_native\":{},\"photo_stage\":\"{}\",",
                "\"photo_upgrading\":{},\"photo_source_size\":{},\"photo_output_size\":{},",
                "\"photo_cache_bytes\":{},\"photo_cache_hits\":{},\"photo_cache_misses\":{},",
                "\"photo_cancelled\":{},\"photo_discarded\":{},\"photo_evicted\":{}"
            ),
            self.playback().load_generation(),
            scalar(selection),
            scalar(index),
            scalar(index.filter(|_| ready)),
            native,
            stage,
            self.photos.upgrading,
            dims(frame.map(|f| f.pixels.source)),
            dims(frame.map(|f| f.pixels.size)),
            bytes,
            self.photos.hits,
            self.photos.misses,
            self.photos.cancelled,
            self.photos.discarded,
            self.photos.evicted
        )
    }
}
