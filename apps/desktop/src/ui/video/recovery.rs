//! A failed load relinquishes its player identity. Only this window can
//! retain the interrupted occurrence, until the next input or media load.
use crate::{startup::Mode, ui::Desktop};
use gpui::{Context, FocusHandle, Window};
use iris_app::{LoadId, LocalBatch, Phase, Player, QueueAction};
use iris_base::rt::CancelToken;
use iris_media::{SoftwareProbe, SoftwareResume};
use std::time::Duration;

#[derive(Clone, Copy)]
struct Point {
    load: LoadId,
    revision: u64,
    row: usize,
    position: Duration,
}

impl Point {
    fn capture(player: &Player, rows: &LocalBatch, load: LoadId, revision: u64) -> Option<Self> {
        let state = player.state();
        let row = player.queue_target()?;
        (player.is_current(load)
            && matches!(player.phase(), Phase::Playing | Phase::Paused)
            && player.follows_batch(rows)
            && player.queue_row() == Some(row)
            && state.can_step_frames
            && !state.still_image
            && !state.ended
            && !state.position.is_zero()
            && state.position < state.duration?)
            .then_some(Self {
                load,
                revision,
                row,
                position: state.position,
            })
    }

    fn current(
        self,
        retained: LoadId,
        player: &Player,
        rows: &LocalBatch,
        revision: u64,
        row: usize,
    ) -> bool {
        self.load == retained
            && self.revision == revision
            && self.row == row
            && player.phase() == Phase::Failed
            && player.follows_batch(rows)
            && player.queue_target() == Some(row)
            && player.queue_row() == Some(row)
    }
}

pub(in crate::ui) struct Recovery {
    point: Point,
    stop: CancelToken,
    focus: FocusHandle,
    ready: Option<SoftwareResume>,
    opening: Option<LoadId>,
}

impl Drop for Recovery {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Recovery {
    pub(in crate::ui) fn starting(&self, player: &Player) -> bool {
        self.opening.is_some_and(|load| player.is_current(load))
    }

    pub(in crate::ui) fn take(&mut self, id: LoadId) -> Option<SoftwareResume> {
        if self.opening != Some(id) {
            return None;
        }
        self.ready.take()
    }
}

impl Desktop {
    fn recovery_eligible(&self) -> bool {
        self.mode == Mode::Normal
            && self.reference.is_none()
            && self.source_playback.is_none()
            && self.inputs.gallery_source().is_none()
            && !self.inputs.loading_inputs()
            && !self.inputs.slide_resolving()
            && !self.gallery.slideshow_active()
    }

    fn capture_interruption(&self, id: LoadId) -> Option<(Point, SoftwareProbe)> {
        if !self.recovery_eligible() {
            return None;
        }
        let rows = self.inputs.gallery_batch();
        let point = Point::capture(&self.player, rows, id, self.inputs.slide_revision())?;
        let path = rows.items().get(point.row)?.path()?;
        let probe = self.media.as_ref()?.software_probe(path, point.position)?;
        Some((point, probe))
    }

    pub(in crate::ui) fn surface_lost(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.media.as_ref().map(|media| media.id()) else {
            return;
        };
        if !self.player.is_current(id) {
            return;
        }
        let candidate = self.capture_interruption(id);
        self.failed(id, window, cx);
        self.video.disable_surface(window);
        let Some((point, probe)) = candidate else {
            self.message = Some(self.appearance.label(
                "原生视频输出中断，无法恢复此位置。请重新选择媒体。",
                "Native video output stopped. Select the media again to reopen it.",
            ));
            return;
        };
        self.message = Some(self.appearance.label(
            "原生视频输出中断。可重试，也可重新选择媒体。",
            "Native video output stopped. Retry or select the media again.",
        ));
        let stop = CancelToken::new();
        self.recovery = Some(Recovery {
            point,
            stop: stop.clone(),
            focus: cx.focus_handle().tab_index(10).tab_stop(true),
            ready: None,
            opening: None,
        });
        // Let the old player release its decoder and any thumbnail slot first.
        let retiring = self.retiring.clone();
        cx.spawn_in(window, async move |view, cx| {
            let retired = if let Some(previous) = retiring {
                previous.await.is_ok()
            } else {
                true
            };
            let checked = if retired && !stop.is_cancelled() {
                cx.background_executor().spawn(async move { probe.check(&stop) }).await
            } else {
                None
            };
            let _ = view.update_in(cx, |view, _, cx| {
                if !view.recovery_current(point.load, point.row) {
                    let _ = view.recovery.take_if(|r| r.point.load == point.load && r.opening.is_none());
                    return;
                }
                if let Some(ticket) = checked {
                    if let Some(offer) = view.recovery.as_mut() {
                        offer.ready = Some(ticket);
                    }
                } else {
                    view.recovery = None;
                    view.message = Some(view.appearance.label(
                        "未能确认软件输出或原文件已变化。请重新选择媒体。",
                        "Software playback could not be verified or the file changed. Select the media again.",
                    ));
                }
                cx.notify();
            });
        }).detach();
    }

    fn recovery_current(&self, id: LoadId, row: usize) -> bool {
        self.recovery_eligible()
            && self.recovery.as_ref().is_some_and(|offer| {
                offer.opening.is_none()
                    && offer.point.current(
                        id,
                        &self.player,
                        self.inputs.gallery_batch(),
                        self.inputs.slide_revision(),
                        row,
                    )
            })
    }

    pub(in crate::ui) fn software_offer(
        &self,
        row: usize,
    ) -> Option<(LoadId, &FocusHandle, String)> {
        let offer = self.recovery.as_ref()?;
        offer.ready.as_ref()?;
        let point = offer.point;
        if !self.recovery_current(point.load, row) {
            return None;
        }
        let s = point.position.as_secs();
        let label = self
            .appearance
            .label("软件恢复至", "Restore with software at");
        Some((
            point.load,
            &offer.focus,
            format!("{label} {:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60),
        ))
    }

    pub(in crate::ui) fn recover_video(
        &mut self,
        id: LoadId,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open()
            || self.choosing
            || !window.is_window_active()
            || !window.is_visible()
            || !self.recovery_current(id, row)
        {
            return;
        }
        let Some(offer) = self.recovery.as_mut().filter(|r| r.ready.is_some()) else {
            return;
        };
        // Leave the existing queue intact. Do not claim progress or invoke
        // a second automatic resume before the user presses Play.
        let Some(request) = self.player.recover_local(self.inputs.gallery_batch(), row) else {
            return;
        };
        offer.opening = Some(request.id());
        self.inputs.request();
        self.dispatch_queue(QueueAction::Open(request), false, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::{LocalInput, PlaybackMode, State};

    fn batch() -> LocalBatch {
        let root = if cfg!(windows) { "C:/clips" } else { "/clips" };
        LocalBatch::route(
            ["a.mp4", "b.mp4", "a.mp4", "c.mp4"]
                .map(|name| LocalInput::File(std::path::Path::new(root).join(name))),
        )
    }

    fn interrupted() -> State {
        State {
            can_step_frames: true,
            duration: Some(Duration::from_secs(120)),
            position: Duration::from_millis(31250),
            ..State::default()
        }
    }

    #[test]
    fn retry_keeps_the_exact_occurrence_and_shuffle_round() {
        let rows = batch();
        let mut player = Player::default();
        let load = player.open_batch(&rows, 2).unwrap().id();
        assert!(player.observe(load, interrupted()));
        for _ in 0..3 {
            player.cycle_playback_mode();
        }
        assert_eq!(player.playback_mode(), PlaybackMode::Shuffle);
        let order = player.queue_order().collect::<Vec<_>>();
        let at = Point::capture(&player, &rows, load, 7).unwrap();
        assert_eq!(at.position, Duration::from_millis(31250));
        assert!(!at.current(load, &player, &rows, 7, 2));
        assert!(player.failed(load));
        assert!(!at.current(load, &player, &rows, 7, 0));
        assert!(!at.current(load, &player, &rows, 8, 2));
        assert!(!at.current(load, &player, &batch(), 7, 2));
        assert!(at.current(load, &player, &rows, 7, 2));
        assert!(player.recover_local(&rows, 0).is_none());
        assert!(player.recover_local(&batch(), 2).is_none());
        let next = player.recover_local(&rows, 2).unwrap();
        assert_ne!(next.id(), load);
        assert_eq!(player.queue_target(), Some(2));
        assert_eq!(player.queue_order().collect::<Vec<_>>(), order);
        assert_eq!(player.playback_mode(), PlaybackMode::Shuffle);
        assert!(!at.current(load, &player, &rows, 7, 2));
        assert!(player.failed(next.id()));
        assert!(!at.current(next.id(), &player, &rows, 7, 2));
    }

    #[test]
    fn recovery_does_not_clear_the_next_insert() {
        use iris_app::resume::{ContentId, ContentRevision, MediaKey, ProfileId};
        let rows = batch();
        let mut player = Player::default();
        let first = player.open_batch(&rows, 0).unwrap().id();
        assert!(player.observe(first, interrupted()));
        let next = MediaKey {
            profile: ProfileId(7),
            content: ContentId(9),
            revision: ContentRevision(1),
        };
        player.play_next(first, next.profile, &[next]).unwrap();
        assert!(player.failed(first));
        let resumed = player.recover_local(&rows, 0).unwrap().id();
        assert!(player.recover_local(&rows, 0).is_none());
        assert!(player.observe(
            resumed,
            State {
                ended: true,
                ..interrupted()
            }
        ));
        assert!(
            matches!(player.advance_on_eof(resumed), Some(QueueAction::Resolve(grant)) if grant.media() == next)
        );
        assert!(player.advance_on_eof(resumed).is_none());
    }

    #[test]
    fn no_resume_for_unconfirmed_video_or_different_window() {
        let rows = batch();
        let mut player = Player::default();
        let id = player.open_batch(&rows, 0).unwrap().id();
        assert!(Point::capture(&player, &rows, id, 2).is_none());
        for state in [
            State {
                can_step_frames: false,
                ..interrupted()
            },
            State {
                duration: None,
                ..interrupted()
            },
            State {
                position: Duration::ZERO,
                ..interrupted()
            },
            State {
                position: Duration::from_secs(120),
                ..interrupted()
            },
        ] {
            assert!(player.observe(id, state));
            assert!(Point::capture(&player, &rows, id, 2).is_none());
        }
        assert!(player.observe(id, interrupted()));
        let at = Point::capture(&player, &rows, id, 2).unwrap();
        let mut peer = Player::default();
        let other = peer.open_batch(&rows, 0).unwrap().id();
        assert!(peer.observe(other, interrupted()));
        assert!(peer.failed(other));
        assert!(!at.current(other, &peer, &rows, 2, 0));
        assert!(player.close());
        assert!(!at.current(id, &player, &rows, 2, 0));
    }
}
