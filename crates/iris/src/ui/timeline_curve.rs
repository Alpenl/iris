//! Window-local loudness curve for the media under the timeline.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{Context, Task};
use iris_base::rt::CancelToken;
use iris_core::library::Kind;
use iris_core::player::{LoudnessKey, LoudnessScan, TrackKind};

use super::WindowShell;

/// Skipping through a playlist should not start a decode for every item.
const SETTLE_DELAY: Duration = Duration::from_secs(1);
const MAX_CACHED_CURVES: usize = 64;

struct ScanJob {
    cancel: CancelToken,
    _task: Task<()>,
}

impl Drop for ScanJob {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(Default)]
pub(in crate::ui) struct TimelineCurveState {
    source: Option<(PathBuf, i64)>,
    curve: Option<Arc<[f32]>>,
    job: Option<ScanJob>,
    /// Most recent last. A silent track is remembered as `None`.
    finished: VecDeque<(LoudnessKey, Option<Arc<[f32]>>)>,
}

impl TimelineCurveState {
    pub(in crate::ui) fn curve(&self) -> Option<&Arc<[f32]>> {
        self.curve.as_ref()
    }

    /// Stops the scan and hides the curve. Finished curves stay available.
    pub(in crate::ui) fn stop(&mut self) {
        self.source = None;
        self.curve = None;
        self.job = None;
    }

    pub(in crate::ui) fn clear(&mut self) {
        self.stop();
        self.finished.clear();
    }

    fn recall(&mut self, key: &LoudnessKey) -> Option<Option<Arc<[f32]>>> {
        let index = self.finished.iter().position(|(known, _)| known == key)?;
        let entry = self.finished.remove(index)?;
        let curve = entry.1.clone();
        self.finished.push_back(entry);
        Some(curve)
    }

    fn remember(&mut self, key: LoudnessKey, curve: Option<Arc<[f32]>>) {
        self.finished.retain(|(known, _)| *known != key);
        self.finished.push_back((key, curve));
        while self.finished.len() > MAX_CACHED_CURVES {
            self.finished.pop_front();
        }
    }
}

impl WindowShell {
    fn timeline_curve_source(&self) -> Option<(PathBuf, i64)> {
        if !self.settings().timeline_curve {
            return None;
        }
        let view = self.playback_view();
        let state = view.state();
        if !view.is_loaded()
            || view.is_failed()
            || !matches!(view.kind(), Some(Kind::Audio | Kind::Video))
            || state.is_live
            || !state.duration.is_finite()
            || state.duration <= 0.
        {
            return None;
        }
        // An external track has another file and numbering than the media itself.
        let track = view
            .selected_track(TrackKind::Audio)
            .filter(|track| !track.external)?;
        Some((view.current()?.to_path_buf(), track.id))
    }

    /// Keeps the scan bound to the current file and audio track.
    pub(in crate::ui) fn sync_timeline_curve(&mut self, cx: &mut Context<Self>) {
        let source = self.timeline_curve_source();
        if self.timeline_curve.source == source {
            return;
        }
        self.timeline_curve.stop();
        self.timeline_curve.source.clone_from(&source);
        let Some((path, track)) = source else {
            return;
        };
        let cancel = CancelToken::default();
        let signal = cancel.clone();
        let task = cx.spawn(async move |this, cx| {
            let key = cx
                .background_executor()
                .spawn(async move { LoudnessKey::read(&path, track) })
                .await;
            let Some(key) = key else {
                return;
            };
            let known = this.update(cx, |shell, cx| {
                let known = shell.timeline_curve.recall(&key);
                if let Some(curve) = &known {
                    shell.timeline_curve.curve.clone_from(curve);
                    shell.notify_ui(cx);
                }
                known.is_some()
            });
            if known.unwrap_or(true) {
                return;
            }
            cx.background_executor().timer(SETTLE_DELAY).await;
            let Ok(duration) = this.update(cx, |shell, _| shell.playback_view().state().duration)
            else {
                return;
            };
            let Some(mut scan) = LoudnessScan::new(key.clone(), duration) else {
                return;
            };
            loop {
                let token = signal.clone();
                let (next, step) = cx
                    .background_executor()
                    .spawn(async move {
                        let step = scan.step(&token);
                        (scan, step)
                    })
                    .await;
                scan = next;
                if signal.is_cancelled() {
                    return;
                }
                let done = match step {
                    Ok(done) => done,
                    Err(err) => {
                        // Audio may end before the video. Keep the scanned part.
                        log::debug!("timeline curve scan stopped: {err:#}");
                        true
                    }
                };
                let curve: Option<Arc<[f32]>> = scan.curve().map(Into::into);
                let applied = this.update(cx, |shell, cx| {
                    shell.timeline_curve.curve.clone_from(&curve);
                    if done {
                        shell.timeline_curve.remember(key.clone(), curve);
                    }
                    shell.notify_ui(cx);
                });
                if done || applied.is_err() {
                    return;
                }
            }
        });
        self.timeline_curve.job = Some(ScanJob {
            cancel,
            _task: task,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finished_curves_are_bounded_and_survive_a_media_change() {
        // Any regular file has a key.
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let key = |track| LoudnessKey::read(&path, track).unwrap();
        let mut state = TimelineCurveState::default();
        for track in 1..=MAX_CACHED_CURVES as i64 {
            state.remember(key(track), Some(vec![0.5].into()));
        }
        // Recalling the oldest entry protects it from the next eviction.
        assert!(state.recall(&key(1)).is_some());
        state.remember(key(1000), None);
        assert_eq!(state.finished.len(), MAX_CACHED_CURVES);
        assert!(state.recall(&key(2)).is_none());
        assert_eq!(state.recall(&key(1000)), Some(None));
        state.stop();
        assert!(state.recall(&key(1)).is_some());
        state.clear();
        assert!(state.recall(&key(1)).is_none());
    }
}
