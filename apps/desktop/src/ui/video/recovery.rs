//! A failed load relinquishes its player identity. Only this window can
//! retain the interrupted occurrence, until the next input or media load.
use crate::ui::Desktop;
use gpui::{Context, FocusHandle, Window};
use iris_app::{
    LoadId, LocalBatch, Phase, Player, QueueAction, playlist::SourceBrowser, resume::ProfileId,
};
use iris_base::rt::CancelToken;
use iris_media::{SoftwareProbe, SoftwareResume};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Binding {
    Local,
    Library {
        profile: ProfileId,
        session: u64,
        scope: u64,
        source_row: usize,
    },
}

#[derive(Clone, Copy)]
struct Point {
    load: LoadId,
    revision: u64,
    row: usize,
    position: Duration,
    binding: Binding,
}

impl Point {
    fn capture(
        player: &Player,
        rows: &LocalBatch,
        source: Option<(&SourceBrowser, u64)>,
        load: LoadId,
        revision: u64,
    ) -> Option<Self> {
        let state = player.state();
        if !player.is_current(load)
            || !matches!(player.phase(), Phase::Playing | Phase::Paused)
            || !state.can_step_frames
            || state.still_image
            || state.ended
            || state.position.is_zero()
            || state.position >= state.duration?
        {
            return None;
        }
        let (row, binding) = match source {
            Some((browser, session)) => {
                let source_row = player.source_target(browser)?;
                if player.queue_row() != Some(source_row) {
                    return None;
                }
                (
                    source_row.checked_add(1)?,
                    Binding::Library {
                        profile: browser.profile(),
                        session,
                        scope: browser.scope(),
                        source_row,
                    },
                )
            }
            None => {
                let row = player.queue_target()?;
                if !player.follows_batch(rows) || player.queue_row() != Some(row) {
                    return None;
                }
                (row, Binding::Local)
            }
        };
        Some(Self {
            load,
            revision,
            row,
            position: state.position,
            binding,
        })
    }

    fn current(
        self,
        retained: LoadId,
        player: &Player,
        rows: &LocalBatch,
        source: Option<(&SourceBrowser, u64)>,
        revision: u64,
        row: usize,
    ) -> bool {
        if self.load != retained
            || self.revision != revision
            || self.row != row
            || player.phase() != Phase::Failed
        {
            return false;
        }
        match (self.binding, source) {
            (Binding::Local, None) => {
                player.follows_batch(rows)
                    && player.queue_target() == Some(row)
                    && player.queue_row() == Some(row)
            }
            (
                Binding::Library {
                    profile,
                    session,
                    scope,
                    source_row,
                },
                Some((browser, current_session)),
            ) => {
                current_session == session
                    && browser.profile() == profile
                    && browser.scope() == scope
                    && row == source_row + 1
                    && player.source_target(browser) == Some(source_row)
                    && player.queue_row() == Some(source_row)
            }
            _ => false,
        }
    }
}

pub(in crate::ui) struct Recovery {
    point: Point,
    stop: CancelToken,
    drain: Option<async_channel::Receiver<()>>,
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
        self.mode.allows_surface_recovery()
            && self.reference.is_none()
            && self.source_playback.is_none()
            && !self.inputs.loading_inputs()
            && !self.inputs.slide_resolving()
            && !self.gallery.slideshow_active()
    }

    /// Cancel and chain all in-flight standalone `libmpv` preview tasks
    /// (`SoftwareProbe::check`, Home `resume_frame`, gallery `poster`) into
    /// `self.retiring` so window close and app quit wait for libmpv teardown.
    // Wired from `Desktop::stop` in `ui/mod.rs` by `@integrator`; remove this allow on merge.
    #[allow(dead_code)]
    pub(in crate::ui) fn attach_preview_drains(&mut self, cx: &mut Context<Self>) {
        use futures::FutureExt;
        let mut drains = Vec::new();
        if let Some(recovery) = &mut self.recovery {
            recovery.stop.cancel();
            if let Some(rx) = recovery.drain.take()
                && !rx.is_closed()
            {
                drains.push(rx);
            }
        }
        drains.extend(self.home.take_drains());
        drains.extend(self.gallery.take_preview_drains());
        if drains.is_empty() {
            return;
        }
        let earlier = self.retiring.take();
        self.retiring = Some(
            cx.background_executor()
                .spawn(async move {
                    let prior = match earlier {
                        Some(task) => task.await,
                        None => Ok(()),
                    };
                    for rx in drains {
                        let _ = rx.recv().await;
                    }
                    prior
                })
                .shared(),
        );
    }

    fn active_recovery_source(&self) -> Option<(&SourceBrowser, u64)> {
        self.inputs.gallery_source()?;
        if !self.library_available() {
            return None;
        }
        let client = self.profile.as_ref()?;
        let session = client.session_id();
        let profile = ProfileId(client.profile_id());
        let browser = self.inputs.recovery_source(session, profile)?;
        Some((browser, session))
    }

    fn capture_interruption(&self, id: LoadId) -> Option<(Point, SoftwareProbe)> {
        if !self.recovery_eligible() {
            return None;
        }
        let source = if self.inputs.gallery_source().is_some() {
            Some(self.active_recovery_source()?)
        } else {
            None
        };
        let rows = self.inputs.gallery_batch();
        let point = Point::capture(&self.player, rows, source, id, self.inputs.slide_revision())?;
        let path = match point.binding {
            Binding::Local => rows.items().get(point.row)?.path()?,
            Binding::Library {
                profile,
                session,
                source_row,
                ..
            } => self.inputs.source_path(session, profile, source_row)?,
        };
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
        let (done_tx, done_rx) = async_channel::bounded::<()>(1);
        self.recovery = Some(Recovery {
            point,
            stop: stop.clone(),
            drain: Some(done_rx),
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
                cx.background_executor()
                    .spawn(async move {
                        let _done = done_tx;
                        probe.check(&stop)
                    })
                    .await
            } else {
                drop(done_tx);
                None
            };
            let _ = view.update_in(cx, |view, _, cx| {
                if !view.recovery_current(point.load, point.row) {
                    let _ = view
                        .recovery
                        .take_if(|r| r.point.load == point.load && r.opening.is_none());
                    return;
                }
                if let Some(ticket) = checked {
                    if let Some(offer) = view.recovery.as_mut() {
                        offer.ready = Some(ticket);
                        offer.drain = None;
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
        })
        .detach();
    }

    fn recovery_current(&self, id: LoadId, row: usize) -> bool {
        if !self.recovery_eligible() {
            return false;
        }
        let source = if self.inputs.gallery_source().is_some() {
            let Some(active) = self.active_recovery_source() else {
                return false;
            };
            Some(active)
        } else {
            None
        };
        self.recovery.as_ref().is_some_and(|offer| {
            offer.opening.is_none()
                && offer.point.current(
                    id,
                    &self.player,
                    self.inputs.gallery_batch(),
                    source,
                    self.inputs.slide_revision(),
                    row,
                )
        })
    }

    pub(crate) fn software_offer(&self, row: usize) -> Option<(LoadId, &FocusHandle, String)> {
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

    pub(crate) fn recover_video(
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
        let Some(binding) = self
            .recovery
            .as_ref()
            .filter(|r| r.ready.is_some())
            .map(|r| r.point.binding)
        else {
            return;
        };
        let request = match binding {
            Binding::Local => self.player.recover_local(self.inputs.gallery_batch(), row),
            Binding::Library {
                profile,
                session,
                source_row,
                ..
            } => {
                let valid = self.library_available()
                    && self
                        .profile
                        .as_ref()
                        .is_some_and(|c| c.session_id() == session && c.profile_id() == profile.0);
                let Some((path, browser)) = valid
                    .then(|| {
                        let p = self
                            .inputs
                            .source_path(session, profile, source_row)?
                            .to_owned();
                        Some((p, self.inputs.recovery_source(session, profile)?))
                    })
                    .flatten()
                else {
                    return;
                };
                self.player.recover_source(browser, source_row, path)
            }
        };
        let Some(request) = request else {
            return;
        };
        if let Some(offer) = self.recovery.as_mut() {
            offer.opening = Some(request.id());
        }
        self.inputs.request();
        self.dispatch_queue(QueueAction::Open(request), false, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{library, profile::ProfileWorker};
    use iris_app::{
        LocalInput, PlaybackMode, State,
        playlist::PlaylistGrant,
        resume::{ContentId, ContentRevision, MediaKey},
    };
    use iris_data::ProfileMode;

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
        let at = Point::capture(&player, &rows, None, load, 7).unwrap();
        assert_eq!(at.position, Duration::from_millis(31250));
        assert!(!at.current(load, &player, &rows, None, 7, 2));
        assert!(player.failed(load));
        assert!(!at.current(load, &player, &rows, None, 7, 0));
        assert!(!at.current(load, &player, &rows, None, 8, 2));
        assert!(!at.current(load, &player, &batch(), None, 7, 2));
        assert!(at.current(load, &player, &rows, None, 7, 2));
        assert!(player.recover_local(&rows, 0).is_none());
        assert!(player.recover_local(&batch(), 2).is_none());
        let next = player.recover_local(&rows, 2).unwrap();
        assert_ne!(next.id(), load);
        assert_eq!(player.queue_target(), Some(2));
        assert_eq!(player.queue_order().collect::<Vec<_>>(), order);
        assert_eq!(player.playback_mode(), PlaybackMode::Shuffle);
        assert!(!at.current(load, &player, &rows, None, 7, 2));
        assert!(player.failed(next.id()));
        assert!(!at.current(next.id(), &player, &rows, None, 7, 2));
    }

    #[test]
    fn recovery_does_not_clear_the_next_insert() {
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
        let Some(QueueAction::Resolve(grant)) = player.advance_on_eof(resumed) else {
            panic!("recovered local EOF must still dispatch queued play_next insert");
        };
        assert_eq!(grant.media(), next);
        assert!(player.advance_on_eof(resumed).is_none());
        drop(grant);
    }

    #[test]
    fn library_local_source_recovers_exact_position_without_resetting_queue() {
        let profile_dir = tempfile::tempdir().unwrap();
        let files = tempfile::tempdir().unwrap();
        let root = files.path().canonicalize().unwrap();
        let clip_a = root.join("one.mp4");
        let clip_b = root.join("two.mp4");
        std::fs::write(&clip_a, b"first").unwrap();
        std::fs::write(&clip_b, b"second").unwrap();
        futures::executor::block_on(async {
            let worker = ProfileWorker::start(
                profile_dir.path().canonicalize().unwrap(),
                ProfileMode::Normal,
            )
            .await
            .unwrap();
            let client = worker.client();
            let session = client.session_id();
            let profile = ProfileId(client.profile_id());
            let (rows, keys) = library::prepare(&client, root.clone(), CancelToken::new())
                .await
                .unwrap()
                .publish(&client)
                .await
                .unwrap();
            let media_keys: Vec<_> = keys.into_iter().skip(1).map(Option::unwrap).collect();
            let key_a = media_keys[0];
            let browser = SourceBrowser::new(profile, media_keys).unwrap();
            let mut player = Player::default();
            let request = player
                .play_source(&browser, &browser.row(1).unwrap())
                .unwrap();
            let (index, verified) =
                library::resolve_entry(&client, clip_b.clone(), CancelToken::new())
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(verified, request.media());
            let open = player
                .resolve_playlist(&request, index.view(), PlaylistGrant::Local(clip_b.clone()))
                .unwrap();
            let load = open.id();
            assert!(player.observe(load, interrupted()));
            player.play_next(load, profile, &[key_a]).unwrap();

            let at = Point::capture(&player, &rows, Some((&browser, session)), load, 3).unwrap();
            assert_eq!(at.row, 2); // batch row 2 corresponds to source_row 1
            assert_eq!(at.position, Duration::from_millis(31250));
            assert!(player.failed(load));

            // Session, scope, or local-mode mismatch must be rejected.
            let other_browser = SourceBrowser::new(profile, [key_a, verified]).unwrap();
            assert!(!at.current(load, &player, &rows, None, 3, 2));
            assert!(!at.current(load, &player, &rows, Some((&browser, session + 1)), 3, 2));
            assert!(!at.current(load, &player, &rows, Some((&other_browser, session)), 3, 2));
            assert!(!at.current(load, &player, &rows, Some((&browser, session)), 3, 1));
            assert!(at.current(load, &player, &rows, Some((&browser, session)), 3, 2));

            let resumed = player.recover_source(&browser, 1, clip_b).unwrap();
            assert_ne!(resumed.id(), load);
            assert_eq!(player.source_target(&browser), Some(1));
            assert!(!at.current(load, &player, &rows, Some((&browser, session)), 3, 2));
            assert!(player.observe(
                resumed.id(),
                State {
                    ended: true,
                    ..interrupted()
                }
            ));
            assert!(
                matches!(player.advance_on_eof(resumed.id()), Some(QueueAction::Resolve(grant)) if grant.media() == key_a)
            );
            worker.shutdown().unwrap();
        });
    }

    #[test]
    fn no_resume_for_unconfirmed_video_or_different_window() {
        let rows = batch();
        let mut player = Player::default();
        let id = player.open_batch(&rows, 0).unwrap().id();
        assert!(Point::capture(&player, &rows, None, id, 2).is_none());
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
            assert!(Point::capture(&player, &rows, None, id, 2).is_none());
        }
        assert!(player.observe(id, interrupted()));
        let at = Point::capture(&player, &rows, None, id, 2).unwrap();
        let mut peer = Player::default();
        let other = peer.open_batch(&rows, 0).unwrap().id();
        assert!(peer.observe(other, interrupted()));
        assert!(peer.failed(other));
        assert!(!at.current(other, &peer, &rows, None, 2, 0));
        assert!(player.close());
        assert!(!at.current(id, &player, &rows, None, 2, 0));
    }
}
