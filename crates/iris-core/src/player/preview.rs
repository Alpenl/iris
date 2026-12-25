//! Bounded, cancellable headless `libmpv` worker for local video seekbar hover previews
//! and local video sidebar thumbnails (`.mov`, `.mp4`, `.mkv`, `.webm`, etc.).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Result;
use futures::channel::mpsc;
use iris_base::rt::{CancelToken, ThreadRole, spawn_thread};
use iris_mpv::{Event, Mpv, RawFrame};

/// Maximum cached hover preview frames for the currently active video.
pub const MAX_HOVER_CACHE: usize = 64;
/// Maximum cached negative hover buckets for the currently active video.
const MAX_HOVER_FAILED: usize = 64;
/// Maximum cached local video thumbnails across directories.
pub const MAX_THUMB_CACHE: usize = 96;
/// Maximum cached playlist first-frame previews.
pub const MAX_FIRST_FRAME_CACHE: usize = 24;
/// Maximum negative-cached failed first-frame paths.
const MAX_FIRST_FRAME_FAILED: usize = 64;
/// Maximum queued local video thumbnail paths awaiting decode.
const MAX_THUMB_QUEUE: usize = 32;
/// Maximum negative-cached failed thumbnail paths.
const MAX_THUMB_FAILED: usize = 128;
/// Maximum buffered ready notifications awaiting UI drain.
const MAX_READY_EVENTS: usize = 64;
/// Maximum permitted dimension (width or height) for a decoded preview frame.
const MAX_PREVIEW_SIDE: u32 = 240;
/// Strict per-frame byte budget (`240 * 240 * 4` = 230_400 bytes, <= 512 KiB).
const MAX_PREVIEW_FRAME_BYTES: usize =
    (MAX_PREVIEW_SIDE as usize) * (MAX_PREVIEW_SIDE as usize) * 4;

const LOAD_TIMEOUT: Duration = Duration::from_secs(8);
const SEEK_TIMEOUT: Duration = Duration::from_secs(3);
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(3);
const POLL_STEP_SECS: f64 = 0.015;

/// Tightly-packed straight-BGRA video frame produced by [`VideoPreviewService`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewFrame {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub bgra: Vec<u8>,
}

/// Completed decode event buffered by [`VideoPreviewService`] for UI consumption.
#[derive(Debug, Clone)]
pub enum PreviewEvent {
    HoverReady {
        path: PathBuf,
        bucket_sec: u32,
        frame: Arc<PreviewFrame>,
    },
    FirstFrameReady {
        path: PathBuf,
        frame: Arc<PreviewFrame>,
    },
    FirstFrameFailed {
        path: PathBuf,
    },
    ThumbnailReady {
        path: PathBuf,
        frame: Arc<PreviewFrame>,
    },
}

impl From<RawFrame> for PreviewFrame {
    fn from(raw: RawFrame) -> Self {
        Self {
            width: raw.width,
            height: raw.height,
            stride: raw.stride,
            bgra: raw.bgra,
        }
    }
}

fn validate_preview_frame(raw: RawFrame) -> Option<PreviewFrame> {
    let row_bytes = (raw.width as usize).checked_mul(4);
    let expected_bytes = row_bytes.and_then(|row| row.checked_mul(raw.height as usize));
    if raw.width == 0
        || raw.height == 0
        || raw.width > MAX_PREVIEW_SIDE
        || raw.height > MAX_PREVIEW_SIDE
        || raw.stride != row_bytes.unwrap_or(usize::MAX)
        || expected_bytes != Some(raw.bgra.len())
        || raw.bgra.len() > MAX_PREVIEW_FRAME_BYTES
    {
        log::warn!(
            "dropping oversized video preview frame ({}x{}, {} bytes)",
            raw.width,
            raw.height,
            raw.bgra.len()
        );
        return None;
    }
    Some(raw.into())
}

/// Quantizes a hover position (in seconds) into a deterministic integer-second bucket
/// scaled gently by media duration so scrubbing hits cache frequently without stale drift.
pub fn quantize_preview_secs(seconds: f64, duration: f64) -> u32 {
    if !seconds.is_finite() || seconds <= 0.0 {
        return 0;
    }
    let clamped = if duration.is_finite() && duration > 0.0 {
        seconds.clamp(0.0, (duration - 0.05).max(0.0))
    } else {
        seconds.max(0.0)
    };
    let step = if duration.is_finite() && duration > 1800.0 {
        5.0
    } else if duration.is_finite() && duration > 300.0 {
        2.0
    } else {
        1.0
    };
    let bucket = ((clamped / step).floor() * step).max(0.0);
    bucket.min(f64::from(u32::MAX)) as u32
}

/// Chooses the target seek timestamp (in seconds) for a local video thumbnail:
/// roughly 10% of duration or at least 1s, clamped to half the duration (and <= 30s
/// to keep sequential containers snappy), falling back to 0s for short/unknown durations.
pub fn thumbnail_target_secs(duration: f64) -> f64 {
    if !duration.is_finite() || duration <= 0.5 {
        return 0.0;
    }
    let preferred = (duration * 0.10).clamp(1.0, 30.0);
    preferred
        .min((duration - 0.25).max(0.0))
        .min(duration * 0.5)
}

struct LruMap<K> {
    entries: HashMap<K, (u64, Arc<PreviewFrame>)>,
    tick: u64,
}

impl<K> Default for LruMap<K> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            tick: 0,
        }
    }
}

impl<K: Eq + std::hash::Hash + Clone> LruMap<K> {
    fn get(&self, key: &K) -> Option<Arc<PreviewFrame>> {
        self.entries.get(key).map(|(_, frame)| Arc::clone(frame))
    }

    fn touch(&mut self, key: &K) -> Option<Arc<PreviewFrame>> {
        let (stamp, frame) = self.entries.get_mut(key)?;
        self.tick = self.tick.wrapping_add(1);
        *stamp = self.tick;
        Some(Arc::clone(frame))
    }

    fn insert(&mut self, key: K, frame: Arc<PreviewFrame>, capacity: usize) {
        self.tick = self.tick.wrapping_add(1);
        self.entries.insert(key, (self.tick, frame));
        while self.entries.len() > capacity {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (stamp, _))| *stamp)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

struct PreviewLane<K> {
    epoch: u64,
    cache: LruMap<K>,
    failed: HashSet<K>,
    in_flight: Option<K>,
}

impl<K: Eq + std::hash::Hash + Clone> Default for PreviewLane<K> {
    fn default() -> Self {
        Self {
            epoch: 0,
            cache: LruMap::default(),
            failed: HashSet::new(),
            in_flight: None,
        }
    }
}

impl<K: Eq + std::hash::Hash + Clone> PreviewLane<K> {
    fn clear(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.cache.clear();
        self.failed.clear();
        self.in_flight = None;
    }

    fn record_failure(&mut self, key: K, max_failed: usize) {
        if self.failed.len() >= max_failed {
            self.failed.clear();
        }
        self.failed.insert(key);
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct PreviewEpochs {
    hover: u64,
    first_frame: u64,
    thumbnail: u64,
}

struct PreviewState {
    cancel: CancelToken,
    hover_path: Option<PathBuf>,
    hover: PreviewLane<u32>,
    hover_latest: Option<Arc<PreviewFrame>>,
    pending_hover: Option<(PathBuf, u32)>,
    first_frame: PreviewLane<PathBuf>,
    pending_first_frame: Option<PathBuf>,
    thumb: PreviewLane<PathBuf>,
    thumb_queue: VecDeque<PathBuf>,
    ready_events: VecDeque<PreviewEvent>,
    wake_tx: mpsc::Sender<()>,
}

impl PreviewState {
    fn new(wake_tx: mpsc::Sender<()>, cancel: CancelToken) -> Self {
        Self {
            cancel,
            hover_path: None,
            hover: PreviewLane::default(),
            hover_latest: None,
            pending_hover: None,
            first_frame: PreviewLane::default(),
            pending_first_frame: None,
            thumb: PreviewLane::default(),
            thumb_queue: VecDeque::new(),
            ready_events: VecDeque::new(),
            wake_tx,
        }
    }

    fn epochs(&self) -> PreviewEpochs {
        PreviewEpochs {
            hover: self.hover.epoch,
            first_frame: self.first_frame.epoch,
            thumbnail: self.thumb.epoch,
        }
    }

    fn push_event(&mut self, ev: PreviewEvent) {
        while self.ready_events.len() >= MAX_READY_EVENTS {
            self.ready_events.pop_front();
        }
        self.ready_events.push_back(ev);
        let _ = self.wake_tx.try_send(());
    }

    fn clear_hover(&mut self) {
        self.hover.clear();
        self.hover_path = None;
        self.hover_latest = None;
        self.pending_hover = None;
        self.ready_events
            .retain(|ev| !matches!(ev, PreviewEvent::HoverReady { .. }));
    }

    // The path alone cannot distinguish a reopen or an A → B → A switch.
    // Directory thumbnails and first-frame previews remain valid across hover-only boundaries.
    fn invalidated(&self, job: &WorkerJob, started: PreviewEpochs) -> bool {
        self.cancel.is_cancelled()
            || match job {
                WorkerJob::Hover { .. } => self.hover.epoch != started.hover,
                WorkerJob::FirstFrame { .. } => self.first_frame.epoch != started.first_frame,
                WorkerJob::Thumbnail { .. } => self.thumb.epoch != started.thumbnail,
            }
    }

    fn take_job(&mut self) -> Option<WorkerJob> {
        if let Some((path, bucket_sec)) = self.pending_hover.take() {
            self.hover.in_flight = Some(bucket_sec);
            return Some(WorkerJob::Hover { path, bucket_sec });
        }
        if let Some(path) = self.pending_first_frame.take() {
            self.first_frame.in_flight = Some(path.clone());
            return Some(WorkerJob::FirstFrame { path });
        }
        let path = self.thumb_queue.pop_front()?;
        self.thumb.in_flight = Some(path.clone());
        Some(WorkerJob::Thumbnail { path })
    }

    /// Called under the queue lock after decoding outside it. A clear can put the
    /// very same path and bucket back in the queue before this result arrives.
    fn finish_job(&mut self, job: WorkerJob, started: PreviewEpochs, frame: Option<PreviewFrame>) {
        if self.invalidated(&job, started) {
            return;
        }
        match job {
            WorkerJob::Hover { path, bucket_sec } => {
                self.hover.in_flight = None;
                if let Some(frame) = frame {
                    // A → B → A can return here before the worker notices B.
                    if self
                        .pending_hover
                        .as_ref()
                        .is_some_and(|(_, b)| *b == bucket_sec)
                    {
                        self.pending_hover = None;
                    }
                    let frame = Arc::new(frame);
                    self.hover
                        .cache
                        .insert(bucket_sec, Arc::clone(&frame), MAX_HOVER_CACHE);
                    self.hover_latest = Some(Arc::clone(&frame));
                    self.push_event(PreviewEvent::HoverReady {
                        path,
                        bucket_sec,
                        frame,
                    });
                } else if self.pending_hover.is_none() {
                    self.hover.record_failure(bucket_sec, MAX_HOVER_FAILED);
                }
            }
            WorkerJob::FirstFrame { path } => {
                self.first_frame.in_flight = None;
                if let Some(frame) = frame {
                    if self.pending_first_frame.as_ref() == Some(&path) {
                        self.pending_first_frame = None;
                    }
                    let frame = Arc::new(frame);
                    self.first_frame.cache.insert(
                        path.clone(),
                        Arc::clone(&frame),
                        MAX_FIRST_FRAME_CACHE,
                    );
                    self.push_event(PreviewEvent::FirstFrameReady { path, frame });
                } else if self.pending_first_frame.is_some() {
                    // Superseded by a newer playlist selection.
                } else if self.pending_hover.is_some() || self.hover.epoch != started.hover {
                    // Preempted by a timeline hover; retry once hover clears.
                    self.pending_first_frame = Some(path);
                } else {
                    self.first_frame
                        .record_failure(path.clone(), MAX_FIRST_FRAME_FAILED);
                    self.push_event(PreviewEvent::FirstFrameFailed { path });
                }
            }
            WorkerJob::Thumbnail { path } => {
                self.thumb.in_flight = None;
                if let Some(frame) = frame {
                    let frame = Arc::new(frame);
                    self.thumb
                        .cache
                        .insert(path.clone(), Arc::clone(&frame), MAX_THUMB_CACHE);
                    self.push_event(PreviewEvent::ThumbnailReady { path, frame });
                } else if self.pending_hover.is_some()
                    || self.hover.epoch != started.hover
                    || self.pending_first_frame.is_some()
                    || self.first_frame.epoch != started.first_frame
                {
                    // A preempting hover or first-frame request can itself be cleared before
                    // commit. Retry instead of negative-caching an interrupted thumbnail.
                    if !self.thumb_queue.contains(&path) {
                        if self.thumb_queue.len() >= MAX_THUMB_QUEUE {
                            self.thumb_queue.pop_back();
                        }
                        self.thumb_queue.push_front(path);
                    }
                } else {
                    self.thumb.record_failure(path, MAX_THUMB_FAILED);
                }
            }
        }
    }
}

struct PreviewShared {
    state: Mutex<PreviewState>,
    mpv: Mutex<Option<Arc<Mpv>>>,
    condvar: Condvar,
    cancel: CancelToken,
}

#[derive(Debug, PartialEq, Eq)]
enum WorkerJob {
    Hover { path: PathBuf, bucket_sec: u32 },
    FirstFrame { path: PathBuf },
    Thumbnail { path: PathBuf },
}

/// Single-worker headless `libmpv` preview & thumbnail extraction service.
///
/// Owns one registered [`ThreadRole::VideoPreviewWorker`] thread and joins it
/// synchronously on [`Self::shutdown`] / [`Drop`].
pub struct VideoPreviewService {
    shared: Arc<PreviewShared>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl VideoPreviewService {
    /// Starts the preview worker thread and returns `(service, wake_rx)` where `wake_rx`
    /// receives coalesced notifications whenever a new frame or thumbnail is cached.
    pub fn new() -> Result<(Self, mpsc::Receiver<()>)> {
        let (shared, wake_rx) = Self::new_shared();
        let worker_shared = Arc::clone(&shared);
        let handle = spawn_thread(ThreadRole::VideoPreviewWorker, move || {
            worker_loop(worker_shared);
        })?;
        Ok((
            Self {
                shared,
                worker: Mutex::new(Some(handle)),
            },
            wake_rx,
        ))
    }

    fn new_shared() -> (Arc<PreviewShared>, mpsc::Receiver<()>) {
        let (wake_tx, wake_rx) = mpsc::channel(1);
        let cancel = CancelToken::new();
        let shared = Arc::new(PreviewShared {
            state: Mutex::new(PreviewState::new(wake_tx, cancel.clone())),
            mpv: Mutex::new(None),
            condvar: Condvar::new(),
            cancel,
        });
        (shared, wake_rx)
    }

    /// Side-effect-free lookup of a cached seekbar hover frame for `(path, bucket_sec)`.
    pub fn cached_hover(&self, path: &Path, bucket_sec: u32) -> Option<Arc<PreviewFrame>> {
        let st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if st.hover_path.as_deref() != Some(path) {
            return None;
        }
        st.hover.cache.get(&bucket_sec)
    }

    /// Side-effect-free lookup of the most recently decoded hover frame for `path`
    /// (used to keep hover scrubbing visually steady while a neighboring bucket decodes).
    pub fn latest_hover_for(&self, path: &Path) -> Option<Arc<PreviewFrame>> {
        let st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if st.hover_path.as_deref() != Some(path) {
            return None;
        }
        st.hover_latest.clone()
    }

    /// Requests a seekbar hover frame for `(path, bucket_sec)`.
    ///
    /// Returns immediately with the cached frame on hit; otherwise coalesces the request
    /// into the single pending hover slot and wakes the worker. Changing `path` evicts
    /// the previous video's hover cache.
    pub fn request_hover(&self, path: PathBuf, bucket_sec: u32) -> Option<Arc<PreviewFrame>> {
        let mut st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if st.cancel.is_cancelled() {
            return None;
        }
        if st.hover_path.as_deref() != Some(path.as_path()) {
            if st.hover_path.is_some() {
                st.clear_hover();
            }
            st.hover_path = Some(path.clone());
        }
        if let Some(hit) = st.hover.cache.touch(&bucket_sec) {
            st.hover_latest = Some(Arc::clone(&hit));
            return Some(hit);
        }
        if st.hover.failed.contains(&bucket_sec) {
            return None;
        }
        // Mouse move, hover entry and button press can all request the
        // same bucket. Requeuing it would interrupt its own load or seek.
        // After another bucket was queued, the worker may already have
        // cancelled this one. Keep the newest request in that case.
        if st
            .pending_hover
            .as_ref()
            .is_some_and(|(_, b)| *b == bucket_sec)
            || (st.pending_hover.is_none() && st.hover.in_flight == Some(bucket_sec))
        {
            return None;
        }
        st.pending_hover = Some((path, bucket_sec));
        self.shared.condvar.notify_one();
        None
    }

    /// Discards queued, decoding and completed hover work without losing thumbnails.
    pub fn clear_hover_cache(&self) {
        let mut st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        st.clear_hover();
        self.shared.condvar.notify_one();
    }

    /// Evicts all in-memory hover preview, first-frame, and thumbnail caches, failure caches,
    /// pending queues, and buffered ready events.
    pub fn clear_all(&self) {
        let mut st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        st.clear_hover();
        st.first_frame.clear();
        st.pending_first_frame = None;
        st.thumb.clear();
        st.thumb_queue.clear();
        st.ready_events.clear();
        // Also release the decoder's last loaded file when no new jobs arrive.
        self.shared.condvar.notify_one();
    }

    /// Side-effect-free lookup of a cached first-frame preview for `path`.
    pub fn cached_first_frame(&self, path: &Path) -> Option<Arc<PreviewFrame>> {
        let st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        st.first_frame.cache.get(&path.to_path_buf())
    }

    /// Side-effect-free check whether first-frame extraction for `path` previously failed.
    pub fn is_first_frame_failed(&self, path: &Path) -> bool {
        let st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        st.first_frame.failed.contains(path)
    }

    /// Side-effect-free check whether first-frame extraction for `path` is pending or in flight.
    pub fn is_first_frame_loading(&self, path: &Path) -> bool {
        let st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        !st.cancel.is_cancelled()
            && (st.pending_first_frame.as_deref() == Some(path)
                || st.first_frame.in_flight.as_deref() == Some(path))
    }

    /// Requests the first frame (`t = 0`) of a local video without touching timeline hover caches
    /// or main playback. Returns immediately on cache hit; otherwise coalesces into the single
    /// pending first-frame slot (prioritized ahead of background directory thumbnails).
    pub fn request_first_frame(&self, path: PathBuf) -> Option<Arc<PreviewFrame>> {
        let mut st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if st.cancel.is_cancelled() {
            return None;
        }
        if let Some(hit) = st.first_frame.cache.touch(&path) {
            return Some(hit);
        }
        if st.first_frame.failed.contains(&path) {
            return None;
        }
        if st.pending_first_frame.as_ref() == Some(&path)
            || (st.pending_first_frame.is_none()
                && st.first_frame.in_flight.as_deref() == Some(path.as_path()))
        {
            return None;
        }
        st.pending_first_frame = Some(path);
        self.shared.condvar.notify_one();
        None
    }

    /// Side-effect-free lookup of a cached local video thumbnail.
    pub fn cached_thumbnail(&self, path: &Path) -> Option<Arc<PreviewFrame>> {
        let st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        st.thumb.cache.get(&path.to_path_buf())
    }

    /// Side-effect-free check whether `path` is eligible to be queued for thumbnail decode.
    pub fn needs_thumbnail(&self, path: &Path) -> bool {
        let st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if st.cancel.is_cancelled() {
            return false;
        }
        !st.thumb.cache.entries.contains_key(path)
            && !st.thumb.failed.contains(path)
            && st.thumb.in_flight.as_deref() != Some(path)
            && !st.thumb_queue.iter().any(|p| p == path)
    }

    /// Enqueues a local video path for bounded background thumbnail extraction.
    pub fn request_thumbnail(&self, path: PathBuf) {
        let mut st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if st.cancel.is_cancelled()
            || st.thumb.cache.touch(&path).is_some()
            || st.thumb.failed.contains(&path)
            || st.thumb.in_flight.as_deref() == Some(path.as_path())
            || st.thumb_queue.iter().any(|p| p == &path)
        {
            return;
        }
        while st.thumb_queue.len() >= MAX_THUMB_QUEUE {
            st.thumb_queue.pop_front();
        }
        st.thumb_queue.push_back(path);
        self.shared.condvar.notify_one();
    }

    /// Drains completed preview/thumbnail decode events produced since the last wake.
    pub fn drain_events(&self) -> Vec<PreviewEvent> {
        let mut st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        st.ready_events.drain(..).collect()
    }

    /// Cancels in-flight work and synchronously joins the worker thread.
    pub fn shutdown(&self) {
        self.shared.cancel.cancel();
        {
            let mut st = self
                .shared
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            st.pending_hover = None;
            st.pending_first_frame = None;
            st.thumb_queue.clear();
            self.shared.condvar.notify_all();
        }
        {
            let mpv = self
                .shared
                .mpv
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Some(mpv) = mpv {
                let _ = mpv.command_async(&["quit"]);
                mpv.wakeup();
            }
        }
        if let Some(handle) = self
            .worker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            let _ = handle.join();
        }
        let stale_mpv = self
            .shared
            .mpv
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        drop(stale_mpv);
    }
}

impl Drop for VideoPreviewService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn create_preview_mpv() -> Result<Mpv> {
    let mut mpv = Mpv::create()?;
    for (k, v) in [
        ("vo", "null"),
        ("ao", "null"),
        ("aid", "no"),
        ("sid", "no"),
        ("hwdec", "no"),
        // We need one scaled keyframe. Automatic frame threading queues
        // many full-size frames while the main player is seeking too.
        ("vd-lavc-threads", "2"),
        ("config", "no"),
        ("access-references", "no"),
        ("hr-seek", "no"),
        (
            "vf",
            "scale=w=240:h=240:force_original_aspect_ratio=decrease:flags=fast_bilinear",
        ),
        ("idle", "yes"),
        ("keep-open", "yes"),
        ("pause", "yes"),
        ("terminal", "no"),
        ("input-default-bindings", "no"),
        ("input-vo-keyboard", "no"),
        ("autoload-files", "no"),
        ("sub-auto", "no"),
    ] {
        mpv.set_option(k, v)?;
    }
    super::backend::disable_optional_mpv_scripts(&mut mpv)?;
    mpv.initialize()?;
    Ok(mpv)
}

struct ClearSharedMpv<'a>(&'a Mutex<Option<Arc<Mpv>>>);

impl Drop for ClearSharedMpv<'_> {
    fn drop(&mut self) {
        let taken = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        drop(taken);
    }
}

fn worker_loop(shared: Arc<PreviewShared>) {
    let _clear_mpv = ClearSharedMpv(&shared.mpv);
    let mut mpv: Option<Arc<Mpv>> = None;
    let mut loaded_path: Option<PathBuf> = None;
    let mut last_epochs = PreviewEpochs::default();
    let mut next_seek_id: u64 = 1;

    loop {
        let (job, started) = {
            let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if shared.cancel.is_cancelled() {
                    return;
                }
                let job = st.take_job();
                let epochs = st.epochs();
                if job.is_some() || epochs != last_epochs {
                    break (job, epochs);
                }
                st = shared
                    .condvar
                    .wait(st)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };

        if started != last_epochs {
            // The same path may now name a different file.
            loaded_path = None;
            last_epochs = started;
            if let Some(mpv_ref) = mpv.as_deref() {
                let _ = mpv_ref.command_async(&["stop"]);
            }
        }
        let Some(job) = job else {
            continue;
        };

        if mpv.is_none() {
            match create_preview_mpv() {
                Ok(instance) => {
                    let instance = Arc::new(instance);
                    if shared.cancel.is_cancelled() {
                        return;
                    }
                    *shared.mpv.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some(Arc::clone(&instance));
                    if shared.cancel.is_cancelled() {
                        return;
                    }
                    mpv = Some(instance);
                }
                Err(err) => {
                    log::warn!("video preview mpv init failed: {err:#}");
                    shared.cancel.cancel();
                    let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
                    st.hover.in_flight = None;
                    st.first_frame.in_flight = None;
                    st.thumb.in_flight = None;
                    st.pending_hover = None;
                    st.pending_first_frame = None;
                    st.thumb_queue.clear();
                    return;
                }
            }
        }
        let Some(mpv_ref) = mpv.as_deref() else {
            return;
        };

        let is_superseded = || {
            let st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            st.invalidated(&job, started)
                || st.pending_hover.is_some()
                || (!matches!(job, WorkerJob::Hover { .. }) && st.pending_first_frame.is_some())
        };
        let frame = match &job {
            WorkerJob::Hover { path, bucket_sec } => decode_hover_frame(
                mpv_ref,
                &mut loaded_path,
                path,
                f64::from(*bucket_sec),
                &mut next_seek_id,
                &shared.cancel,
                &is_superseded,
            ),
            WorkerJob::FirstFrame { path } => decode_first_frame(
                mpv_ref,
                &mut loaded_path,
                path,
                &mut next_seek_id,
                &shared.cancel,
                &is_superseded,
            ),
            WorkerJob::Thumbnail { path } => decode_thumbnail_frame(
                mpv_ref,
                &mut loaded_path,
                path,
                &mut next_seek_id,
                &shared.cancel,
                &is_superseded,
            ),
        };
        if shared.cancel.is_cancelled() {
            return;
        }
        let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.finish_job(job, started, frame);
    }
}

fn drain_pending_events(mpv: &Mpv) {
    while mpv.wait_event(0.0).is_some() {}
}

fn has_active_video_track(mpv: &Mpv) -> bool {
    mpv.get_property_string("vid")
        .is_ok_and(|vid| !vid.is_empty() && vid != "no")
}

fn load_file_paused(
    mpv: &Mpv,
    path: &Path,
    start_sec: Option<f64>,
    cancel: &CancelToken,
    is_superseded: &dyn Fn() -> bool,
) -> bool {
    if cancel.is_cancelled() || is_superseded() {
        return false;
    }
    let Some(path_str) = path.to_str() else {
        return false;
    };
    if !path.is_file() {
        return false;
    }
    drain_pending_events(mpv);
    let start_str = start_sec
        .filter(|s| s.is_finite() && *s > 0.0)
        .map(|s| format!("{s:.3}"));
    let mut opts: Vec<(&str, &str)> = vec![("pause", "yes")];
    if let Some(ref s) = start_str {
        opts.push(("start", s.as_str()));
    }
    let Ok(entry_id) = mpv.loadfile_with_options(path_str, "replace", &opts) else {
        return false;
    };

    let deadline = Instant::now() + LOAD_TIMEOUT;
    let mut started = false;
    let mut loaded = false;
    while Instant::now() < deadline && !cancel.is_cancelled() && !is_superseded() {
        match mpv.wait_event(POLL_STEP_SECS) {
            Some(Event::StartFile(id)) if id == entry_id => {
                started = true;
            }
            Some(Event::FileLoaded) if started => {
                if !has_active_video_track(mpv) {
                    return false;
                }
                loaded = true;
            }
            Some(Event::PlaybackRestart) if loaded => {
                return has_active_video_track(mpv);
            }
            Some(Event::EndFile {
                playlist_entry_id, ..
            }) if playlist_entry_id == entry_id => {
                return false;
            }
            Some(Event::Shutdown) => return false,
            _ => {}
        }
    }
    false
}

fn seek_and_wait(
    mpv: &Mpv,
    sec: f64,
    next_seek_id: &mut u64,
    cancel: &CancelToken,
    is_superseded: &dyn Fn() -> bool,
) -> bool {
    if cancel.is_cancelled() || is_superseded() {
        return false;
    }
    drain_pending_events(mpv);
    let seek_id = *next_seek_id;
    *next_seek_id = next_seek_id.wrapping_add(1).max(1);
    let target = format!("{:.3}", sec.max(0.0));
    if mpv
        .command_with_reply(seek_id, &["seek", &target, "absolute+keyframes"])
        .is_err()
    {
        return false;
    }
    let deadline = Instant::now() + SEEK_TIMEOUT;
    let mut saw_seek = false;
    while Instant::now() < deadline && !cancel.is_cancelled() && !is_superseded() {
        match mpv.wait_event(POLL_STEP_SECS) {
            Some(Event::CommandReply { id, error }) if id == seek_id && error < 0 => {
                return false;
            }
            Some(Event::Seek) => {
                saw_seek = true;
            }
            Some(Event::PlaybackRestart) if saw_seek => {
                if !mpv.get_property_string("seeking").is_ok_and(|s| s == "yes") {
                    return true;
                }
            }
            Some(Event::EndFile { .. } | Event::Shutdown) => return false,
            _ => {}
        }
    }
    false
}

fn wait_capture_step(mpv: &Mpv) -> bool {
    let mut ev = mpv.wait_event(POLL_STEP_SECS);
    while let Some(event) = ev {
        if matches!(event, Event::Shutdown | Event::EndFile { .. }) {
            return false;
        }
        ev = mpv.wait_event(0.0);
    }
    true
}

fn capture_frame(
    mpv: &Mpv,
    loaded_path: &mut Option<PathBuf>,
    cancel: &CancelToken,
    is_superseded: &dyn Fn() -> bool,
    timeout: Duration,
) -> Option<PreviewFrame> {
    let deadline = Instant::now() + timeout;
    loop {
        if cancel.is_cancelled() || is_superseded() {
            return None;
        }
        match mpv.screenshot_raw_video() {
            Ok(raw) => return validate_preview_frame(raw),
            Err(_) if Instant::now() < deadline => {
                if !wait_capture_step(mpv) {
                    *loaded_path = None;
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
}

fn decode_hover_frame(
    mpv: &Mpv,
    loaded_path: &mut Option<PathBuf>,
    path: &Path,
    sec: f64,
    next_seek_id: &mut u64,
    cancel: &CancelToken,
    is_superseded: &dyn Fn() -> bool,
) -> Option<PreviewFrame> {
    if loaded_path.as_deref() == Some(path) {
        if !seek_and_wait(mpv, sec, next_seek_id, cancel, is_superseded) {
            *loaded_path = None;
            if cancel.is_cancelled() || is_superseded() {
                return None;
            }
            if !load_file_paused(mpv, path, Some(sec), cancel, is_superseded) {
                return None;
            }
            *loaded_path = Some(path.to_path_buf());
        }
    } else {
        *loaded_path = None;
        if !load_file_paused(mpv, path, Some(sec), cancel, is_superseded) {
            return None;
        }
        *loaded_path = Some(path.to_path_buf());
    }
    capture_frame(mpv, loaded_path, cancel, is_superseded, CAPTURE_TIMEOUT)
}

fn decode_first_frame(
    mpv: &Mpv,
    loaded_path: &mut Option<PathBuf>,
    path: &Path,
    next_seek_id: &mut u64,
    cancel: &CancelToken,
    is_superseded: &dyn Fn() -> bool,
) -> Option<PreviewFrame> {
    if loaded_path.as_deref() == Some(path) {
        if !seek_and_wait(mpv, 0.0, next_seek_id, cancel, is_superseded) {
            *loaded_path = None;
            if cancel.is_cancelled() || is_superseded() {
                return None;
            }
            if !load_file_paused(mpv, path, None, cancel, is_superseded) {
                return None;
            }
            *loaded_path = Some(path.to_path_buf());
        }
    } else {
        *loaded_path = None;
        if !load_file_paused(mpv, path, None, cancel, is_superseded) {
            return None;
        }
        *loaded_path = Some(path.to_path_buf());
    }
    capture_frame(mpv, loaded_path, cancel, is_superseded, CAPTURE_TIMEOUT)
}

fn decode_thumbnail_frame(
    mpv: &Mpv,
    loaded_path: &mut Option<PathBuf>,
    path: &Path,
    next_seek_id: &mut u64,
    cancel: &CancelToken,
    is_superseded: &dyn Fn() -> bool,
) -> Option<PreviewFrame> {
    if loaded_path.as_deref() != Some(path) {
        *loaded_path = None;
        if !load_file_paused(mpv, path, None, cancel, is_superseded) {
            return None;
        }
        *loaded_path = Some(path.to_path_buf());
    }
    let duration = mpv.get_property_f64("duration").unwrap_or(0.0);
    let target = thumbnail_target_secs(duration);
    let mut sought_ok = true;
    if target > 0.25 {
        sought_ok = seek_and_wait(mpv, target, next_seek_id, cancel, is_superseded);
        if !sought_ok {
            *loaded_path = None;
            if cancel.is_cancelled() || is_superseded() {
                return None;
            }
        }
    }
    if sought_ok
        && let Some(frame) = capture_frame(mpv, loaded_path, cancel, is_superseded, CAPTURE_TIMEOUT)
    {
        return Some(frame);
    }
    if target > 0.0 && !cancel.is_cancelled() && !is_superseded() {
        let ready = if loaded_path.as_deref() == Some(path) {
            if seek_and_wait(mpv, 0.0, next_seek_id, cancel, is_superseded) {
                true
            } else {
                *loaded_path = None;
                false
            }
        } else if !sought_ok {
            if load_file_paused(mpv, path, None, cancel, is_superseded) {
                *loaded_path = Some(path.to_path_buf());
                true
            } else {
                false
            }
        } else {
            false
        };
        if ready {
            return capture_frame(
                mpv,
                loaded_path,
                cancel,
                is_superseded,
                Duration::from_millis(700),
            );
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::{Duration, Instant};

    use iris_base::rt::{ThreadRole, live_threads};
    use iris_mpv::RawFrame;

    use super::{
        LruMap, MAX_HOVER_CACHE, MAX_PREVIEW_FRAME_BYTES, MAX_PREVIEW_SIDE, MAX_THUMB_QUEUE,
        PreviewEpochs, PreviewEvent, PreviewFrame, VideoPreviewService, WorkerJob,
        quantize_preview_secs, thumbnail_target_secs, validate_preview_frame,
    };

    static PREVIEW_WORKER_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn write_test_y4m(
        dir: &crate::test_util::TestDir,
        name: &str,
        frames: usize,
        red: bool,
    ) -> PathBuf {
        let path = dir.join(name);
        let mut y4m = Vec::from(b"YUV4MPEG2 W32 H16 F10:1 Ip A1:1 C420jpeg\n".as_slice());
        let (y_val, u_val, v_val) = if red {
            (76u8, 85u8, 255u8)
        } else {
            (29u8, 255u8, 107u8)
        };
        for _ in 0..frames {
            y4m.extend_from_slice(b"FRAME\n");
            y4m.resize(y4m.len() + 32 * 16, y_val);
            y4m.resize(y4m.len() + 16 * 8, u_val);
            y4m.resize(y4m.len() + 16 * 8, v_val);
        }
        std::fs::write(&path, &y4m).expect("write test y4m");
        path
    }

    #[test]
    fn quantization_and_thumbnail_target_handle_edge_durations() {
        assert_eq!(quantize_preview_secs(-1.0, 60.0), 0);
        assert_eq!(quantize_preview_secs(f64::NAN, 60.0), 0);
        assert_eq!(quantize_preview_secs(12.9, 60.0), 12);
        assert_eq!(quantize_preview_secs(60.0, 60.0), 59);
        assert_eq!(quantize_preview_secs(15.5, 600.0), 14);
        assert_eq!(quantize_preview_secs(103.0, 3600.0), 100);

        assert_eq!(thumbnail_target_secs(0.0), 0.0);
        assert_eq!(thumbnail_target_secs(f64::NAN), 0.0);
        assert_eq!(thumbnail_target_secs(0.4), 0.0);
        assert!((thumbnail_target_secs(1.0) - 0.5).abs() < 1e-6);
        assert!((thumbnail_target_secs(5.0) - 1.0).abs() < 1e-6);
        assert!((thumbnail_target_secs(60.0) - 6.0).abs() < 1e-6);
        assert!((thumbnail_target_secs(3600.0) - 30.0).abs() < 1e-6);
    }

    #[test]
    fn lru_map_evicts_least_recently_used_entry_at_capacity() {
        let mut cache = LruMap::default();
        let mk = |tag: u8| {
            Arc::new(PreviewFrame {
                width: 1,
                height: 1,
                stride: 4,
                bgra: vec![tag, 0, 0, 255],
            })
        };
        cache.insert(1u32, mk(1), 2);
        cache.insert(2u32, mk(2), 2);
        // Touch 1 so 2 becomes LRU.
        assert_eq!(cache.touch(&1).unwrap().bgra[0], 1);
        cache.insert(3u32, mk(3), 2);
        assert_eq!(cache.len(), 2);
        assert!(cache.get(&1).is_some());
        assert!(cache.get(&2).is_none());
        assert!(cache.get(&3).is_some());
    }

    #[test]
    fn service_decodes_hover_preview_and_thumbnail_and_joins_cleanly_on_drop() {
        let _guard = PREVIEW_WORKER_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dir = crate::test_util::TestDir::new("video-preview");
        let clip_red = write_test_y4m(&dir, "sample_red.y4m", 30, true);
        let clip_blue = write_test_y4m(&dir, "sample_blue.y4m", 20, false);

        let before_threads = live_threads(ThreadRole::VideoPreviewWorker);
        let (service, mut wake_rx) = VideoPreviewService::new().expect("start preview service");

        // 1. Request hover preview on clip_red at t=1s.
        assert!(service.request_hover(clip_red.clone(), 1).is_none());
        let deadline = Instant::now() + Duration::from_secs(15);
        let hover = loop {
            if let Some(frame) = service.cached_hover(&clip_red, 1) {
                break frame;
            }
            assert!(Instant::now() < deadline, "hover preview timed out");
            let _ = wake_rx.try_recv();
            std::thread::sleep(Duration::from_millis(15));
        };
        assert_eq!(hover.width, 240);
        assert_eq!(hover.height, 120);
        let center =
            ((hover.height / 2) as usize * hover.width as usize + (hover.width / 2) as usize) * 4;
        let px = &hover.bgra[center..center + 4];
        assert!(
            px[2] > 210 && px[0] < 40 && px[3] == 0xFF,
            "expected red BGRA hover pixel, got {px:?}"
        );
        // Cache hit is immediate.
        assert!(service.request_hover(clip_red.clone(), 1).is_some());
        assert!(service.latest_hover_for(&clip_red).is_some());

        // Switching video evicts previous hover cache immediately.
        assert!(service.request_hover(clip_blue.clone(), 0).is_none());
        assert!(service.cached_hover(&clip_red, 1).is_none());

        // 2. Request thumbnail for clip_blue.
        assert!(service.needs_thumbnail(&clip_blue));
        service.request_thumbnail(clip_blue.clone());
        let deadline = Instant::now() + Duration::from_secs(15);
        let thumb = loop {
            if let Some(frame) = service.cached_thumbnail(&clip_blue) {
                break frame;
            }
            assert!(Instant::now() < deadline, "thumbnail decode timed out");
            let _ = wake_rx.try_recv();
            std::thread::sleep(Duration::from_millis(15));
        };
        assert_eq!(thumb.width, 240);
        assert_eq!(thumb.height, 120);
        let px_b = &thumb.bgra[center..center + 4];
        assert!(
            px_b[0] > 210 && px_b[2] < 40 && px_b[3] == 0xFF,
            "expected blue BGRA thumbnail pixel, got {px_b:?}"
        );
        assert!(!service.needs_thumbnail(&clip_blue));

        // 3. Explicit hover clear empties hover cache.
        service.clear_hover_cache();
        assert!(service.latest_hover_for(&clip_blue).is_none());
        assert_eq!(MAX_HOVER_CACHE, 64);

        drop(service);
        assert_eq!(live_threads(ThreadRole::VideoPreviewWorker), before_threads);
    }

    #[test]
    fn hover_seeks_on_same_video_decode_distinct_frames_without_stale_poisoning() {
        let _guard = PREVIEW_WORKER_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dir = crate::test_util::TestDir::new("video-preview-multicolor");
        let path = dir.join("tri_color.y4m");
        // 4.5s at 10fps: [0.0..1.5s) red, [1.5..3.0s) green, [3.0..4.5s) blue
        // (1.5s bands give comfortable margin for keyframe/byte seek rounding).
        let mut y4m = Vec::from(b"YUV4MPEG2 W32 H16 F10:1 Ip A1:1 C420jpeg\n".as_slice());
        for &(y_val, u_val, v_val) in &[(76u8, 85u8, 255u8), (150, 44, 21), (29, 255, 107)] {
            for _ in 0..15 {
                y4m.extend_from_slice(b"FRAME\n");
                y4m.resize(y4m.len() + 32 * 16, y_val);
                y4m.resize(y4m.len() + 16 * 8, u_val);
                y4m.resize(y4m.len() + 16 * 8, v_val);
            }
        }
        std::fs::write(&path, &y4m).expect("write multicolor y4m");

        let (service, mut wake_rx) = VideoPreviewService::new().expect("start preview service");
        let wait_bucket = |bucket: u32, wake_rx: &mut futures::channel::mpsc::Receiver<()>| {
            assert!(service.request_hover(path.clone(), bucket).is_none());
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                if let Some(frame) = service.cached_hover(&path, bucket) {
                    return frame;
                }
                assert!(Instant::now() < deadline, "hover bucket {bucket} timed out");
                let _ = wake_rx.try_recv();
                std::thread::sleep(Duration::from_millis(15));
            }
        };
        let center_px = |f: &PreviewFrame| -> [u8; 4] {
            let idx = ((f.height / 2) as usize * f.width as usize + (f.width / 2) as usize) * 4;
            f.bgra[idx..idx + 4].try_into().unwrap()
        };

        // 0s -> red (BGRA: R high, G/B low)
        let f0 = wait_bucket(0, &mut wake_rx);
        let p0 = center_px(&f0);
        assert!(
            p0[2] > 200 && p0[1] < 50 && p0[0] < 50 && p0[3] == 0xFF,
            "bucket 0 expected red BGRA, got {p0:?}"
        );

        // Same file seek to 4s -> blue (BGRA: B high, G/R low)
        let f4 = wait_bucket(4, &mut wake_rx);
        let p4 = center_px(&f4);
        assert!(
            p4[0] > 200 && p4[1] < 50 && p4[2] < 50 && p4[3] == 0xFF,
            "bucket 4 expected blue BGRA (must not capture stale 0s frame), got {p4:?}"
        );

        // Same file seek to 2s -> green (BGRA: G high, B/R low)
        let f2 = wait_bucket(2, &mut wake_rx);
        let p2 = center_px(&f2);
        assert!(
            p2[1] > 200 && p2[0] < 50 && p2[2] < 50 && p2[3] == 0xFF,
            "bucket 2 expected green BGRA (must not capture stale 4s frame), got {p2:?}"
        );
    }

    #[test]
    fn validate_preview_frame_rejects_oversized_and_empty_frames() {
        assert!(
            validate_preview_frame(RawFrame {
                width: 0,
                height: 16,
                stride: 0,
                bgra: Vec::new(),
            })
            .is_none()
        );
        assert!(
            validate_preview_frame(RawFrame {
                width: MAX_PREVIEW_SIDE + 1,
                height: 16,
                stride: (MAX_PREVIEW_SIDE as usize + 1) * 4,
                bgra: vec![0; (MAX_PREVIEW_SIDE as usize + 1) * 16 * 4],
            })
            .is_none()
        );
        assert!(
            validate_preview_frame(RawFrame {
                width: 16,
                height: MAX_PREVIEW_SIDE + 1,
                stride: 64,
                bgra: vec![0; 16 * (MAX_PREVIEW_SIDE as usize + 1) * 4],
            })
            .is_none()
        );
        assert!(
            validate_preview_frame(RawFrame {
                width: MAX_PREVIEW_SIDE,
                height: MAX_PREVIEW_SIDE,
                stride: (MAX_PREVIEW_SIDE as usize) * 4,
                bgra: vec![0; MAX_PREVIEW_FRAME_BYTES + 4],
            })
            .is_none()
        );
        assert!(
            validate_preview_frame(RawFrame {
                width: MAX_PREVIEW_SIDE,
                height: MAX_PREVIEW_SIDE,
                stride: (MAX_PREVIEW_SIDE as usize) * 4,
                bgra: vec![0; MAX_PREVIEW_FRAME_BYTES],
            })
            .is_some()
        );
        assert!(
            validate_preview_frame(RawFrame {
                width: 16,
                height: 2,
                stride: 68,
                bgra: vec![0; 16 * 2 * 4],
            })
            .is_none(),
            "non-tight stride must be rejected"
        );
        assert!(
            validate_preview_frame(RawFrame {
                width: 16,
                height: 2,
                stride: 16 * 4,
                bgra: vec![0; 16 * 2 * 4 - 1],
            })
            .is_none(),
            "truncated pixel buffers must be rejected"
        );
    }

    #[test]
    fn tall_aspect_video_is_capped_on_both_axes_and_within_byte_budget() {
        let _guard = PREVIEW_WORKER_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dir = crate::test_util::TestDir::new("video-preview-tall");
        let path = dir.join("tall.y4m");
        // 16x256 (1:16) clip: uncapped `scale=w=240:h=-2` would produce 240x3840 (~3.6 MiB).
        let mut y4m = Vec::from(b"YUV4MPEG2 W16 H256 F10:1 Ip A1:1 C420jpeg\n".as_slice());
        for _ in 0..10 {
            y4m.extend_from_slice(b"FRAME\n");
            y4m.resize(y4m.len() + 16 * 256, 76);
            y4m.resize(y4m.len() + 8 * 128, 85);
            y4m.resize(y4m.len() + 8 * 128, 255);
        }
        std::fs::write(&path, &y4m).expect("write tall y4m");

        let (service, mut wake_rx) = VideoPreviewService::new().expect("start preview service");
        service.request_thumbnail(path.clone());
        let deadline = Instant::now() + Duration::from_secs(15);
        let frame = loop {
            if let Some(frame) = service.cached_thumbnail(&path) {
                break frame;
            }
            assert!(Instant::now() < deadline, "tall thumbnail timed out");
            let _ = wake_rx.try_recv();
            std::thread::sleep(Duration::from_millis(15));
        };
        assert!(
            frame.width <= MAX_PREVIEW_SIDE && frame.height <= MAX_PREVIEW_SIDE,
            "expected both axes <= {MAX_PREVIEW_SIDE}, got {}x{}",
            frame.width,
            frame.height
        );
        assert!(
            frame.bgra.len() <= MAX_PREVIEW_FRAME_BYTES,
            "frame bytes {} exceeded cap {MAX_PREVIEW_FRAME_BYTES}",
            frame.bgra.len()
        );
        assert_eq!(frame.height, MAX_PREVIEW_SIDE);
        service.shutdown();
    }

    #[test]
    fn corrupt_empty_and_audio_only_files_fail_fast_negative_cache_and_recover() {
        let _guard = PREVIEW_WORKER_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dir = crate::test_util::TestDir::new("video-preview-recovery");
        let empty = dir.join("empty.mp4");
        std::fs::write(&empty, b"").unwrap();
        let corrupt = dir.join("corrupt.mkv");
        std::fs::write(&corrupt, b"not-a-valid-media-container-payload").unwrap();
        let audio_only = dir.join("audio_only.mp4");
        let mut mp3_frame = [0u8; 417];
        mp3_frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x64]);
        std::fs::write(&audio_only, mp3_frame.repeat(10)).unwrap();
        let valid = write_test_y4m(&dir, "valid.y4m", 15, true);

        let before_threads = live_threads(ThreadRole::VideoPreviewWorker);
        let (service, mut wake_rx) = VideoPreviewService::new().expect("start preview service");

        // Queue invalid/audio-only files ahead of a valid clip to verify fast failure,
        // negative caching, and worker recovery without wedging.
        let started = Instant::now();
        service.request_thumbnail(empty.clone());
        service.request_thumbnail(corrupt.clone());
        service.request_thumbnail(audio_only.clone());
        service.request_thumbnail(valid.clone());

        let deadline = Instant::now() + Duration::from_secs(15);
        while service.cached_thumbnail(&valid).is_none() {
            assert!(
                Instant::now() < deadline,
                "valid thumbnail timed out after corrupt/audio-only files"
            );
            let _ = wake_rx.try_recv();
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "corrupt/audio-only files should fail fast without stalling worker ({:?})",
            started.elapsed()
        );
        for bad in [&empty, &corrupt, &audio_only] {
            assert!(service.cached_thumbnail(bad).is_none());
            assert!(
                !service.needs_thumbnail(bad),
                "failed file {} must be negative-cached",
                bad.display()
            );
        }

        // Also decode a hover frame, then verify `clear_all()` evicts all caches & negative caches.
        assert!(service.request_hover(valid.clone(), 0).is_none());
        let deadline = Instant::now() + Duration::from_secs(15);
        while service.cached_hover(&valid, 0).is_none() {
            assert!(Instant::now() < deadline, "hover timed out");
            let _ = wake_rx.try_recv();
            std::thread::sleep(Duration::from_millis(15));
        }
        service.clear_all();
        assert!(service.cached_thumbnail(&valid).is_none());
        assert!(service.cached_hover(&valid, 0).is_none());
        assert!(service.latest_hover_for(&valid).is_none());
        assert!(service.needs_thumbnail(&empty));
        assert!(service.needs_thumbnail(&valid));
        assert!(service.drain_events().is_empty());

        service.shutdown();
        assert_eq!(live_threads(ThreadRole::VideoPreviewWorker), before_threads);
    }

    #[test]
    fn hover_request_preempts_queued_thumbnails_and_resumes_them() {
        let _guard = PREVIEW_WORKER_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dir = crate::test_util::TestDir::new("video-preview-preempt");
        let thumbs: Vec<PathBuf> = (0..3)
            .map(|i| write_test_y4m(&dir, &format!("thumb_{i}.y4m"), 20, i % 2 == 0))
            .collect();
        let hover_clip = write_test_y4m(&dir, "hover.y4m", 20, false);

        let (service, mut wake_rx) = VideoPreviewService::new().expect("start preview service");
        for path in &thumbs {
            service.request_thumbnail(path.clone());
        }
        assert!(service.request_hover(hover_clip.clone(), 0).is_none());

        let deadline = Instant::now() + Duration::from_secs(15);
        while service.cached_hover(&hover_clip, 0).is_none()
            || thumbs.iter().any(|p| service.cached_thumbnail(p).is_none())
        {
            assert!(
                Instant::now() < deadline,
                "hover or preempted thumbnails timed out: hover={}, thumbs={:?}",
                service.cached_hover(&hover_clip, 0).is_some(),
                thumbs
                    .iter()
                    .map(|p| (
                        service.cached_thumbnail(p).is_some(),
                        service.needs_thumbnail(p)
                    ))
                    .collect::<Vec<_>>()
            );
            let _ = wake_rx.try_recv();
            std::thread::sleep(Duration::from_millis(15));
        }

        service.shutdown();
    }

    // Drive the real worker's two locked steps separately to control exactly what
    // happens during decode, including clears and requests for the identical key.
    fn manual_service() -> VideoPreviewService {
        VideoPreviewService {
            shared: VideoPreviewService::new_shared().0,
            worker: Mutex::new(None),
        }
    }

    fn take_job(service: &VideoPreviewService) -> (WorkerJob, PreviewEpochs) {
        let mut state = service.shared.state.lock().unwrap();
        let job = state.take_job().expect("expected pending decode");
        let epochs = state.epochs();
        (job, epochs)
    }

    fn finish(
        service: &VideoPreviewService,
        (job, epoch): (WorkerJob, PreviewEpochs),
        tag: Option<u8>,
    ) {
        let frame = tag.map(|tag| PreviewFrame {
            width: 1,
            height: 1,
            stride: 4,
            bgra: vec![tag, 0, 0, 255],
        });
        service
            .shared
            .state
            .lock()
            .unwrap()
            .finish_job(job, epoch, frame);
    }

    #[test]
    fn same_bucket_movement_does_not_cancel_itself_or_lose_a_return_to_that_bucket() {
        let path = PathBuf::from("hover.mp4");
        for first_result in [None, Some(1)] {
            let service = manual_service();
            service.request_hover(path.clone(), 7);
            let decoding = take_job(&service);
            for _ in 0..5 {
                service.request_hover(path.clone(), 7);
                assert!(service.shared.state.lock().unwrap().pending_hover.is_none());
            }
            service.request_hover(path.clone(), 9);
            service.request_hover(path.clone(), 7);
            finish(&service, decoding, first_result);
            if first_result.is_none() {
                let retry = take_job(&service);
                assert!(matches!(retry.0, WorkerJob::Hover { bucket_sec: 7, .. }));
                finish(&service, retry, Some(2));
            }
            assert!(service.shared.state.lock().unwrap().take_job().is_none());
            assert_eq!(service.drain_events().len(), 1);
            assert_eq!(
                service.cached_hover(&path, 7).unwrap().bgra[0],
                first_result.unwrap_or(2)
            );
            assert!(service.cached_hover(&path, 9).is_none());
        }
    }

    #[test]
    fn clear_discards_completed_frames_ready_events_and_pending_work() {
        let service = manual_service();
        let path = PathBuf::from("clip.mp4");
        service.request_thumbnail(path.clone());
        service.request_hover(path.clone(), 1);
        finish(&service, take_job(&service), Some(1));
        finish(&service, take_job(&service), Some(2));
        let hover = Arc::downgrade(&service.cached_hover(&path, 1).unwrap());
        let thumb = Arc::downgrade(&service.cached_thumbnail(&path).unwrap());
        service.request_hover(path.clone(), 2);
        service.request_thumbnail("pending.mp4".into());
        assert_eq!(service.shared.state.lock().unwrap().ready_events.len(), 2);

        service.clear_all();
        assert!(hover.upgrade().is_none() && thumb.upgrade().is_none());
        assert!(service.latest_hover_for(&path).is_none());
        assert!(service.drain_events().is_empty());
        assert!(service.shared.state.lock().unwrap().take_job().is_none());
    }

    #[test]
    fn clear_ignores_late_thumbnail_success_and_failure_and_accepts_same_path_immediately() {
        let path = PathBuf::from("clip.mp4");
        for old_result in [Some(1), None] {
            let service = manual_service();
            service.request_thumbnail(path.clone());
            let old = take_job(&service);
            assert!(!service.needs_thumbnail(&path));
            service.clear_all();
            assert!(service.needs_thumbnail(&path));
            service.request_thumbnail(path.clone());
            finish(&service, old, old_result);
            assert!(service.cached_thumbnail(&path).is_none());
            assert!(
                !service
                    .shared
                    .state
                    .lock()
                    .unwrap()
                    .thumb
                    .failed
                    .contains(&path)
            );
            assert!(service.drain_events().is_empty());

            let retry = take_job(&service);
            assert_eq!(retry.0, WorkerJob::Thumbnail { path: path.clone() });
            finish(&service, retry, Some(2));
            assert_eq!(service.cached_thumbnail(&path).unwrap().bgra[0], 2);
            assert!(matches!(service.drain_events().as_slice(),
                [PreviewEvent::ThumbnailReady { path: actual, frame }] if actual == &path && frame.bgra[0] == 2));
        }
    }

    #[test]
    fn clear_ignores_late_hover_success_and_failure_for_same_video_and_bucket() {
        let path = PathBuf::from("clip.mp4");
        for old_result in [Some(1), None] {
            let service = manual_service();
            service.request_hover(path.clone(), 7);
            let old = take_job(&service);
            service.clear_all();
            service.request_hover(path.clone(), 7);
            finish(&service, old, old_result);
            assert!(service.cached_hover(&path, 7).is_none());
            assert!(service.latest_hover_for(&path).is_none());
            assert!(service.shared.state.lock().unwrap().hover.failed.is_empty());
            assert!(service.drain_events().is_empty());

            let retry = take_job(&service);
            assert_eq!(
                retry.0,
                WorkerJob::Hover {
                    path: path.clone(),
                    bucket_sec: 7
                }
            );
            finish(&service, retry, Some(2));
            assert_eq!(service.request_hover(path.clone(), 7).unwrap().bgra[0], 2);
            assert!(matches!(service.drain_events().as_slice(),
                [PreviewEvent::HoverReady { path: actual, bucket_sec: 7, frame }] if actual == &path && frame.bgra[0] == 2));
        }
    }

    #[test]
    fn hover_reopen_and_rapid_switch_discard_buffered_pending_and_decoding_frames() {
        let path = PathBuf::from("clip.mp4");
        for switch_away in [false, true] {
            let service = manual_service();
            service.request_thumbnail(path.clone());
            finish(&service, take_job(&service), Some(9));
            service.request_hover(path.clone(), 1);
            finish(&service, take_job(&service), Some(1));
            let buffered = Arc::downgrade(&service.cached_hover(&path, 1).unwrap());
            service.request_hover(path.clone(), 2);
            let decoding = take_job(&service);
            service.request_hover(path.clone(), 3);

            if switch_away {
                service.request_hover("other.mp4".into(), 4);
            } else {
                service.clear_hover_cache();
                assert!(service.shared.state.lock().unwrap().pending_hover.is_none());
            }
            service.request_hover(path.clone(), 2);
            finish(&service, decoding, Some(2));
            assert!(buffered.upgrade().is_none());
            assert!(service.cached_hover(&path, 2).is_none());
            assert!(service.latest_hover_for(&path).is_none());
            assert!(matches!(service.drain_events().as_slice(),
                [PreviewEvent::ThumbnailReady { path: actual, frame }] if actual == &path && frame.bgra[0] == 9));

            let retry = take_job(&service);
            assert_eq!(
                retry.0,
                WorkerJob::Hover {
                    path: path.clone(),
                    bucket_sec: 2
                }
            );
            finish(&service, retry, Some(5));
            assert_eq!(service.cached_hover(&path, 2).unwrap().bgra[0], 5);
            assert!(service.shared.state.lock().unwrap().take_job().is_none());
        }
    }

    #[test]
    fn hover_clear_ignores_old_failure_and_preserves_running_and_queued_thumbnails() {
        let service = manual_service();
        let path = PathBuf::from("clip.mp4");
        service.request_hover(path.clone(), 1);
        let old = take_job(&service);
        service.clear_hover_cache();
        finish(&service, old, None);
        service.request_hover(path.clone(), 1);
        finish(&service, take_job(&service), Some(1));
        assert_eq!(service.cached_hover(&path, 1).unwrap().bgra[0], 1);

        let other = PathBuf::from("other.mp4");
        service.request_thumbnail(path.clone());
        service.request_thumbnail(other.clone());
        let running = take_job(&service);
        service.request_hover(other.clone(), 2);
        service.clear_hover_cache();
        assert!(!service.needs_thumbnail(&path));
        finish(&service, running, Some(2));
        finish(&service, take_job(&service), Some(3));
        assert_eq!(service.cached_thumbnail(&path).unwrap().bgra[0], 2);
        assert_eq!(service.cached_thumbnail(&other).unwrap().bgra[0], 3);
        assert!(matches!(service.drain_events().as_slice(), [
            PreviewEvent::ThumbnailReady { path: a, .. }, PreviewEvent::ThumbnailReady { path: b, .. }
        ] if a == &path && b == &other));
    }

    #[test]
    fn thumbnail_preempted_by_a_since_cleared_hover_retries_before_the_queue() {
        let service = manual_service();
        let path = PathBuf::from("clip.mp4");
        service.request_thumbnail(path.clone());
        service.request_thumbnail("next.mp4".into());
        let interrupted = take_job(&service);
        service.request_hover(path.clone(), 1);
        service.clear_hover_cache();
        finish(&service, interrupted, None);
        let retry = take_job(&service);
        assert_eq!(retry.0, WorkerJob::Thumbnail { path: path.clone() });
        finish(&service, retry, Some(2));
        assert_eq!(service.cached_thumbnail(&path).unwrap().bgra[0], 2);
    }

    #[test]
    fn bounded_queue_deduplicates_evicts_oldest_and_resumes_preempted_job_first() {
        let service = manual_service();
        let path = |n: usize| PathBuf::from(format!("clip_{n}.mp4"));
        let queued = || service.shared.state.lock().unwrap().thumb_queue.clone();
        for n in 0..MAX_THUMB_QUEUE {
            service.request_thumbnail(path(n));
        }
        service.request_thumbnail(path(1));
        assert_eq!(queued().len(), 32);
        assert!(queued().into_iter().eq((0..MAX_THUMB_QUEUE).map(path)));
        service.request_thumbnail(path(MAX_THUMB_QUEUE));
        assert!(queued().into_iter().eq((1..=MAX_THUMB_QUEUE).map(path)));
        assert!(service.needs_thumbnail(&path(0)));

        let interrupted = take_job(&service);
        assert_eq!(interrupted.0, WorkerJob::Thumbnail { path: path(1) });
        service.request_thumbnail(path(1)); // already in flight
        assert_eq!(queued().len(), MAX_THUMB_QUEUE - 1);
        service.request_thumbnail(path(MAX_THUMB_QUEUE + 1)); // full during decode
        service.request_hover(path(0), 1);
        service.request_hover(path(0), 2);
        finish(&service, interrupted, None);
        assert!(queued().into_iter().eq((1..=MAX_THUMB_QUEUE).map(path)));
        assert!(service.needs_thumbnail(&path(MAX_THUMB_QUEUE + 1)));
        let hover = take_job(&service);
        assert_eq!(
            hover.0,
            WorkerJob::Hover {
                path: path(0),
                bucket_sec: 2
            }
        );
        finish(&service, hover, Some(3));
        let resumed = take_job(&service);
        assert_eq!(resumed.0, WorkerJob::Thumbnail { path: path(1) });
        finish(&service, resumed, Some(4));
        service.request_thumbnail(path(1)); // now cached
        assert!(queued().into_iter().eq((2..=MAX_THUMB_QUEUE).map(path)));
    }

    #[test]
    fn first_frame_lane_coalesces_prioritizes_ahead_of_thumbs_and_retries_after_hover() {
        let service = manual_service();
        let a = PathBuf::from("a.mp4");
        let b = PathBuf::from("b.mp4");
        let thumb = PathBuf::from("dir_thumb.mp4");

        service.request_thumbnail(thumb.clone());
        assert!(service.request_first_frame(a.clone()).is_none());
        // Coalesces rapid selection switches so only the latest selection runs.
        assert!(service.request_first_frame(b.clone()).is_none());
        let job = take_job(&service);
        assert_eq!(job.0, WorkerJob::FirstFrame { path: b.clone() });

        // Hover preempts first-frame without losing it or negative-caching it.
        service.request_hover(a.clone(), 4);
        finish(&service, job, None);
        assert!(!service.is_first_frame_failed(&b));
        let hover = take_job(&service);
        assert_eq!(
            hover.0,
            WorkerJob::Hover {
                path: a.clone(),
                bucket_sec: 4
            }
        );
        finish(&service, hover, Some(7));

        let resumed = take_job(&service);
        assert_eq!(resumed.0, WorkerJob::FirstFrame { path: b.clone() });
        finish(&service, resumed, Some(11));
        assert_eq!(service.cached_first_frame(&b).unwrap().bgra[0], 11);
        // Immediate hit on subsequent selection.
        assert_eq!(service.request_first_frame(b.clone()).unwrap().bgra[0], 11);

        // Background thumbnail still executes after first-frame completes.
        let thumb_job = take_job(&service);
        assert_eq!(thumb_job.0, WorkerJob::Thumbnail { path: thumb });
        finish(&service, thumb_job, Some(13));

        // Real failure negative-caches and emits FirstFrameFailed; clear_all resets it.
        let bad = PathBuf::from("bad.mp4");
        assert!(service.request_first_frame(bad.clone()).is_none());
        let bad_job = take_job(&service);
        finish(&service, bad_job, None);
        assert!(service.is_first_frame_failed(&bad));
        let events = service.drain_events();
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, PreviewEvent::FirstFrameFailed { path } if path == &bad))
        );

        service.clear_all();
        assert!(service.cached_first_frame(&b).is_none());
        assert!(!service.is_first_frame_failed(&bad));
    }

    #[test]
    fn service_decodes_true_first_frame_even_after_hover_seek_on_same_video() {
        let _guard = PREVIEW_WORKER_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dir = crate::test_util::TestDir::new("video-preview-first-frame");
        let path = dir.join("red_then_blue.y4m");
        let mut y4m = Vec::from(b"YUV4MPEG2 W32 H16 F10:1 Ip A1:1 C420jpeg\n".as_slice());
        // [0.0..1.5s) red, [1.5..3.5s) blue
        for &(frames, y_val, u_val, v_val) in &[(15usize, 76u8, 85u8, 255u8), (20, 29, 255, 107)] {
            for _ in 0..frames {
                y4m.extend_from_slice(b"FRAME\n");
                y4m.resize(y4m.len() + 32 * 16, y_val);
                y4m.resize(y4m.len() + 16 * 8, u_val);
                y4m.resize(y4m.len() + 16 * 8, v_val);
            }
        }
        std::fs::write(&path, &y4m).expect("write red_then_blue y4m");

        let (service, mut wake_rx) = VideoPreviewService::new().expect("start preview service");
        // Seek the worker into the blue segment via hover first.
        assert!(service.request_hover(path.clone(), 2).is_none());
        let deadline = Instant::now() + Duration::from_secs(15);
        let hover = loop {
            if let Some(frame) = service.cached_hover(&path, 2) {
                break frame;
            }
            assert!(Instant::now() < deadline, "hover preview timed out");
            let _ = wake_rx.try_recv();
            std::thread::sleep(Duration::from_millis(15));
        };
        let center =
            ((hover.height / 2) as usize * hover.width as usize + (hover.width / 2) as usize) * 4;
        assert!(
            hover.bgra[center] > 200 && hover.bgra[center + 2] < 40,
            "expected blue hover pixel at t=2s, got {:?}",
            &hover.bgra[center..center + 4]
        );

        // First-frame request must return the red t=0 frame without evicting hover cache.
        assert!(service.request_first_frame(path.clone()).is_none());
        let deadline = Instant::now() + Duration::from_secs(15);
        let first = loop {
            if let Some(frame) = service.cached_first_frame(&path) {
                break frame;
            }
            assert!(Instant::now() < deadline, "first-frame decode timed out");
            let _ = wake_rx.try_recv();
            std::thread::sleep(Duration::from_millis(15));
        };
        let px = &first.bgra[center..center + 4];
        assert!(
            px[2] > 200 && px[0] < 40 && px[3] == 0xFF,
            "expected red first frame at t=0s, got {px:?}"
        );
        assert!(
            service.cached_hover(&path, 2).is_some(),
            "first-frame request must not evict timeline hover cache"
        );
    }
}
