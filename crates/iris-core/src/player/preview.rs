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
/// Maximum queued local video thumbnail paths awaiting decode.
const MAX_THUMB_QUEUE: usize = 32;
/// Maximum negative-cached failed thumbnail paths.
const MAX_THUMB_FAILED: usize = 128;
/// Maximum buffered ready notifications awaiting UI drain.
const MAX_READY_EVENTS: usize = 64;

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

#[derive(Default)]
struct LruMap<K> {
    entries: HashMap<K, (u64, Arc<PreviewFrame>)>,
    tick: u64,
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

struct PreviewState {
    shutdown: bool,
    hover_path: Option<PathBuf>,
    hover_cache: LruMap<u32>,
    hover_latest: Option<Arc<PreviewFrame>>,
    hover_failed: HashSet<u32>,
    pending_hover: Option<(PathBuf, u32)>,
    thumb_cache: LruMap<PathBuf>,
    thumb_queue: VecDeque<PathBuf>,
    thumb_failed: HashSet<PathBuf>,
    in_flight_thumb: Option<PathBuf>,
    ready_events: VecDeque<PreviewEvent>,
    wake_tx: mpsc::Sender<()>,
}

impl PreviewState {
    fn new(wake_tx: mpsc::Sender<()>) -> Self {
        Self {
            shutdown: false,
            hover_path: None,
            hover_cache: LruMap::default(),
            hover_latest: None,
            hover_failed: HashSet::new(),
            pending_hover: None,
            thumb_cache: LruMap::default(),
            thumb_queue: VecDeque::new(),
            thumb_failed: HashSet::new(),
            in_flight_thumb: None,
            ready_events: VecDeque::new(),
            wake_tx,
        }
    }

    fn push_event(&mut self, ev: PreviewEvent) {
        while self.ready_events.len() >= MAX_READY_EVENTS {
            self.ready_events.pop_front();
        }
        self.ready_events.push_back(ev);
        let _ = self.wake_tx.try_send(());
    }
}

struct PreviewShared {
    state: Mutex<PreviewState>,
    condvar: Condvar,
    cancel: CancelToken,
}

enum WorkerJob {
    Hover { path: PathBuf, bucket_sec: u32 },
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
        let (wake_tx, wake_rx) = mpsc::channel(1);
        let shared = Arc::new(PreviewShared {
            state: Mutex::new(PreviewState::new(wake_tx)),
            condvar: Condvar::new(),
            cancel: CancelToken::new(),
        });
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
        st.hover_cache.get(&bucket_sec)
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
        if st.shutdown {
            return None;
        }
        if st.hover_path.as_deref() != Some(path.as_path()) {
            st.hover_path = Some(path.clone());
            st.hover_cache.clear();
            st.hover_latest = None;
            st.hover_failed.clear();
        }
        if let Some(hit) = st.hover_cache.touch(&bucket_sec) {
            st.hover_latest = Some(Arc::clone(&hit));
            return Some(hit);
        }
        if st.hover_failed.contains(&bucket_sec) {
            return None;
        }
        if st.pending_hover.as_ref() != Some(&(path.clone(), bucket_sec)) {
            st.pending_hover = Some((path, bucket_sec));
            self.shared.condvar.notify_one();
        }
        None
    }

    /// Evicts all hover preview frames and cancels any queued hover request.
    pub fn clear_hover_cache(&self) {
        let mut st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        st.hover_path = None;
        st.hover_cache.clear();
        st.hover_latest = None;
        st.hover_failed.clear();
        st.pending_hover = None;
    }

    /// Side-effect-free lookup of a cached local video thumbnail.
    pub fn cached_thumbnail(&self, path: &Path) -> Option<Arc<PreviewFrame>> {
        let st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        st.thumb_cache.get(&path.to_path_buf())
    }

    /// Side-effect-free check whether `path` is eligible to be queued for thumbnail decode.
    pub fn needs_thumbnail(&self, path: &Path) -> bool {
        let st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if st.shutdown {
            return false;
        }
        !st.thumb_cache.entries.contains_key(path)
            && !st.thumb_failed.contains(path)
            && st.in_flight_thumb.as_deref() != Some(path)
            && !st.thumb_queue.iter().any(|p| p == path)
    }

    /// Enqueues a local video path for bounded background thumbnail extraction.
    pub fn request_thumbnail(&self, path: PathBuf) {
        let mut st = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if st.shutdown
            || st.thumb_cache.touch(&path).is_some()
            || st.thumb_failed.contains(&path)
            || st.in_flight_thumb.as_deref() == Some(path.as_path())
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
            st.shutdown = true;
            st.pending_hover = None;
            st.thumb_queue.clear();
            self.shared.condvar.notify_all();
        }
        if let Some(handle) = self
            .worker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            let _ = handle.join();
        }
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
        ("config", "no"),
        ("access-references", "no"),
        ("hr-seek", "no"),
        ("vf", "scale=w=240:h=-2:flags=fast_bilinear"),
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
    for opt in [
        "osc",
        "load-scripts",
        "ytdl",
        "load-stats-overlay",
        "load-console",
        "load-select",
        "load-positioning",
        "load-context-menu",
        "load-commands",
        "load-auto-profiles",
    ] {
        match mpv.set_option(opt, "no") {
            Ok(()) => {}
            Err(e) if e.code == -5 => {}
            Err(e) => return Err(e.into()),
        }
    }
    mpv.initialize()?;
    Ok(mpv)
}

fn worker_loop(shared: Arc<PreviewShared>) {
    let mut mpv: Option<Mpv> = None;
    let mut loaded_path: Option<PathBuf> = None;

    loop {
        let job = {
            let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if st.shutdown || shared.cancel.is_cancelled() {
                    return;
                }
                if let Some((path, bucket_sec)) = st.pending_hover.take() {
                    break WorkerJob::Hover { path, bucket_sec };
                }
                if let Some(path) = st.thumb_queue.pop_front() {
                    st.in_flight_thumb = Some(path.clone());
                    break WorkerJob::Thumbnail { path };
                }
                st = shared
                    .condvar
                    .wait(st)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };

        if mpv.is_none() {
            match create_preview_mpv() {
                Ok(instance) => mpv = Some(instance),
                Err(err) => {
                    log::warn!("video preview mpv init failed: {err:#}");
                    let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
                    st.in_flight_thumb = None;
                    st.shutdown = true;
                    return;
                }
            }
        }
        let Some(mpv_ref) = mpv.as_ref() else {
            return;
        };

        match job {
            WorkerJob::Hover { path, bucket_sec } => {
                let is_superseded = || {
                    let st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
                    st.shutdown
                        || st.hover_path.as_deref() != Some(path.as_path())
                        || st.pending_hover.is_some()
                };
                let frame = decode_hover_frame(
                    mpv_ref,
                    &mut loaded_path,
                    &path,
                    f64::from(bucket_sec),
                    &shared.cancel,
                    &is_superseded,
                );
                let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
                if st.hover_path.as_deref() == Some(path.as_path()) {
                    match frame {
                        Some(frame) => {
                            let arc = Arc::new(frame);
                            st.hover_cache
                                .insert(bucket_sec, Arc::clone(&arc), MAX_HOVER_CACHE);
                            st.hover_latest = Some(Arc::clone(&arc));
                            st.push_event(PreviewEvent::HoverReady {
                                path,
                                bucket_sec,
                                frame: arc,
                            });
                        }
                        None if !shared.cancel.is_cancelled() && st.pending_hover.is_none() => {
                            if st.hover_failed.len() >= MAX_HOVER_FAILED {
                                st.hover_failed.clear();
                            }
                            st.hover_failed.insert(bucket_sec);
                        }
                        None => {}
                    }
                }
            }
            WorkerJob::Thumbnail { path } => {
                let is_superseded = || {
                    let st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
                    st.shutdown || st.pending_hover.is_some()
                };
                let frame = decode_thumbnail_frame(
                    mpv_ref,
                    &mut loaded_path,
                    &path,
                    &shared.cancel,
                    &is_superseded,
                );
                let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
                st.in_flight_thumb = None;
                match frame {
                    Some(frame) => {
                        let arc = Arc::new(frame);
                        st.thumb_cache
                            .insert(path.clone(), Arc::clone(&arc), MAX_THUMB_CACHE);
                        st.push_event(PreviewEvent::ThumbnailReady { path, frame: arc });
                    }
                    None if !shared.cancel.is_cancelled() && !st.shutdown => {
                        if st.pending_hover.is_some() {
                            // Preempted by a seekbar hover request: re-queue at front so it still decodes.
                            if !st.thumb_queue.iter().any(|p| p == &path) {
                                if st.thumb_queue.len() >= MAX_THUMB_QUEUE {
                                    st.thumb_queue.pop_back();
                                }
                                st.thumb_queue.push_front(path);
                            }
                        } else {
                            if st.thumb_failed.len() >= MAX_THUMB_FAILED {
                                st.thumb_failed.clear();
                            }
                            st.thumb_failed.insert(path);
                        }
                    }
                    None => {}
                }
            }
        }
    }
}

fn drain_pending_events(mpv: &Mpv) {
    while mpv.wait_event(0.0).is_some() {}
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
                loaded = true;
            }
            Some(Event::PlaybackRestart) if loaded => {
                return true;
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
    cancel: &CancelToken,
    is_superseded: &dyn Fn() -> bool,
) -> bool {
    if cancel.is_cancelled() || is_superseded() {
        return false;
    }
    drain_pending_events(mpv);
    let target = format!("{:.3}", sec.max(0.0));
    if mpv
        .command(&["seek", &target, "absolute+keyframes"])
        .is_err()
    {
        return false;
    }
    let deadline = Instant::now() + SEEK_TIMEOUT;
    let mut saw_seek = false;
    while Instant::now() < deadline && !cancel.is_cancelled() && !is_superseded() {
        match mpv.wait_event(POLL_STEP_SECS) {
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

fn capture_frame(
    mpv: &Mpv,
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
            Ok(raw) => return Some(raw.into()),
            Err(_) if Instant::now() < deadline => {
                if matches!(mpv.wait_event(POLL_STEP_SECS), Some(Event::Shutdown)) {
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
    cancel: &CancelToken,
    is_superseded: &dyn Fn() -> bool,
) -> Option<PreviewFrame> {
    if loaded_path.as_deref() == Some(path) {
        if !seek_and_wait(mpv, sec, cancel, is_superseded) {
            if cancel.is_cancelled() || is_superseded() {
                return None;
            }
            *loaded_path = None;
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
    capture_frame(mpv, cancel, is_superseded, CAPTURE_TIMEOUT)
}

fn decode_thumbnail_frame(
    mpv: &Mpv,
    loaded_path: &mut Option<PathBuf>,
    path: &Path,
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
    if target > 0.25 {
        let _ = seek_and_wait(mpv, target, cancel, is_superseded);
    }
    if let Some(frame) = capture_frame(mpv, cancel, is_superseded, CAPTURE_TIMEOUT) {
        return Some(frame);
    }
    if target > 0.0 && !cancel.is_cancelled() && !is_superseded() {
        let _ = seek_and_wait(mpv, 0.0, cancel, is_superseded);
        return capture_frame(mpv, cancel, is_superseded, Duration::from_millis(700));
    }
    None
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::{Duration, Instant};

    use iris_base::rt::{ThreadRole, live_threads};

    use super::{
        LruMap, MAX_HOVER_CACHE, PreviewFrame, VideoPreviewService, quantize_preview_secs,
        thumbnail_target_secs,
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
}
