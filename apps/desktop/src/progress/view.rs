//! Window hooks for the profile-wide progress coordinator.
use super::Desktop;
use crate::{
    progress::{Checkpoint, Choice, Resolution, folders::Folder},
    startup::Mode,
};
use futures::FutureExt;
use gpui::{Context, Window};
use iris_app::{
    AbLoop, Action, Command, LoadId, OpenRequest, Phase, Receipt,
    resume::{Activity, Control, MediaKey, OpenChoice, Target},
};
use iris_base::rt::CancelToken;
use iris_data::ProfileMode;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

impl Desktop {
    /// A verified selection can carry explicit annotations without an
    /// automatic resume session. Only Tracking ever observes or saves time.
    pub(super) fn current_progress(&self) -> Option<Target> {
        let target = self.target.filter(|target| self.holds(*target))?;
        let Some(history) = self.history.as_ref() else {
            return Some(target);
        };
        history
            .borrow()
            .target(ProfileMode::Normal, target.media, target.load)
            .filter(|candidate| *candidate == target)
    }

    fn holds(&self, target: Target) -> bool {
        self.mode == Mode::Normal
            && target.mode == ProfileMode::Normal
            && self.player.is_current(target.load)
            && self.profile.as_ref().is_some_and(|profile| {
                profile.session_id() == target.session
                    && profile.profile_id() == target.media.profile.0
            })
    }

    /// The media that notes, marks and other annotations may attach to.
    pub(super) fn current_media(&self) -> Option<Target> {
        self.current_progress()
            .filter(|target| !target.media.is_loose())
            .or_else(|| self.known.filter(|target| self.holds(*target)))
    }

    /// The file on show was found in the library after it had been opened.
    /// Its position goes on under the identity this load began with.
    pub(super) fn know_media(&mut self, media: MediaKey, load: LoadId) {
        if let Some(profile) = &self.profile {
            self.known = Some(Target {
                session: profile.session_id(),
                mode: ProfileMode::Normal,
                media,
                load,
            });
        }
    }

    pub(super) fn reset_progress(&mut self) {
        if let Some(cancel) = self.progress_cancel.take() {
            cancel.cancel();
        }
        self.tracking = None;
        self.target = None;
        self.known = None;
        self.recent = None;
        self.skip = None;
    }

    pub(super) fn begin_progress(
        &mut self,
        request: OpenRequest,
        verified: Option<MediaKey>,
        explicit_user: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = request.id();
        if !self.player.is_current(id) {
            return;
        }
        let Some(client) = self.profile.clone().filter(|_| self.mode == Mode::Normal) else {
            self.start_request(request, window, cx);
            return;
        };
        let history_enabled = self.history.is_some();
        let folder = if self.reference_mode().preview() || self.source_playback.is_some() {
            None
        } else {
            Folder::capture(&client, ProfileMode::Normal, &request)
        };
        if !history_enabled {
            // Do not look up a standalone file in the library or start a
            // progress load. A folder preference has its own opaque key.
            // The library may already have verified this explicit selection.
            self.target = verified
                .filter(|key| key.profile.0 == client.profile_id())
                .map(|media| Target {
                    session: client.session_id(),
                    mode: ProfileMode::Normal,
                    media,
                    load: id,
                });
            if folder.is_none() {
                self.start_request(request, window, cx);
                return;
            }
        }
        let selection = if history_enabled && explicit_user {
            OpenChoice::capture(&request)
        } else {
            None
        };
        let session = client.session_id();
        let path = request.path().to_owned();
        let cancel = CancelToken::new();
        self.progress_cancel = Some(cancel.clone());
        let worker_cancel = cancel.clone();
        let identity = cx.background_executor().spawn(async move {
            let identity = match (history_enabled, verified) {
                (false, _) => Ok(None),
                (_, Some(media)) => Ok(Some(media)),
                (_, None) => {
                    let found =
                        crate::library::resolve(&client, path.clone(), worker_cancel.clone()).await;
                    let loose = crate::library::loose(&client, &path);
                    if let (Ok(Some(key)), Some(loose)) = (&found, loose) {
                        crate::library::carry_progress(&client, loose, *key).await;
                    }
                    found.map(|key| key.or(loose))
                }
            };
            let rule = match folder {
                Some(folder) if !worker_cancel.is_cancelled() => {
                    folder.read(&client).await.map(Some)
                }
                _ => Ok(None),
            };
            (identity, rule)
        });
        cx.spawn_in(window, async move |view, cx| {
            let (result, rules) = identity.await;
            let snapshot = rules.as_ref().ok().copied().flatten();
            if cancel.is_cancelled() {
                return;
            }
            let opening = view.update_in(cx, |view, _, _| {
                if !view.player.is_current(id)
                    || view.mode != Mode::Normal
                    || view
                        .profile
                        .as_ref()
                        .is_none_or(|p| p.session_id() != session)
                {
                    return None;
                }
                let media = result.as_ref().ok().copied().flatten()?;
                let mut history = view.history.as_ref()?.borrow_mut();
                let target = history.target(ProfileMode::Normal, media, id)?;
                let opening =
                    history.begin(&view.player, target, &request, selection, |parent| {
                        snapshot.and_then(|rule| rule.lookup(parent))
                    })?;
                Some((target, opening))
            });
            let Ok(opening) = opening else {
                return;
            };
            let prepared = match opening {
                Some((target, load)) => Some((target, load.await)),
                None => None,
            };
            let _ = view.update_in(cx, |view, window, cx| {
                if cancel.is_cancelled()
                    || !view.player.is_current(id)
                    || view.mode != Mode::Normal
                    || view
                        .profile
                        .as_ref()
                        .is_none_or(|p| p.session_id() != session)
                {
                    return;
                }
                view.progress_cancel = None;
                let usable = !matches!(prepared, Some((_, Err(_)))) && result.is_ok();
                match prepared {
                    Some((target, Ok(track))) if track.current(&view.player, target) => {
                        view.target = Some(target);
                        if view.current_progress().is_some() {
                            if track.has_candidates()
                                && !view.reference_mode().preview()
                                && view.source_playback.is_none()
                            {
                                view.message = Some(view.resume_notice());
                            }
                            // Recorded with the first saved position, so a photo
                            // or an unplayable file never enters the list.
                            view.recent = (view.source_playback.is_none()
                                && !view.reference_mode().preview())
                            .then(|| (target.media, request.path().to_owned()));
                            view.tracking = Some(track);
                        } else {
                            view.target = None;
                        }
                    }
                    Some((_, Err(_))) => {
                        view.message = Some("无法读取续播记录，本次播放不更改原记录")
                    }
                    None if result.is_err() => {
                        view.message = Some("无法核对媒体身份，本次播放不保存进度")
                    }
                    _ => {}
                }
                if usable && let Some(snapshot) = snapshot {
                    view.bind_folder(
                        &request,
                        snapshot,
                        explicit_user && view.tracking.is_some(),
                        cx,
                    );
                } else if rules.is_err() && view.message.is_none() {
                    view.message = Some("无法读取本目录的跳过设置，本次保留原记录");
                }
                view.start_request(request, window, cx);
            });
        })
        .detach();
    }

    pub(super) fn submitted_progress(&mut self, command: Command, action: Action) {
        let control = match action {
            Action::Toggle if command.action() == Action::Replay => Some(Control::Seek),
            Action::Toggle if self.player.state().paused => Some(Control::Play),
            Action::Toggle => Some(Control::Pause),
            Action::Seek(_)
            | Action::SeekBy(_)
            | Action::FrameForward
            | Action::FrameBack
            | Action::PrevChapter
            | Action::NextChapter => Some(Control::Seek),
            // Queue replay and audio reconfiguration interrupt the clock without
            // claiming control from another window.
            Action::Replay
            | Action::CycleAudio
            | Action::SelectAudio(_)
            | Action::CycleAbLoop
            | Action::ClearAbLoop => None,
            _ => return,
        };
        self.submitted_folder(command);
        if let Some(target) = self.current_progress()
            && let Some(track) = &mut self.tracking
        {
            track.submitted(&self.player, target, command, control);
        }
    }

    pub(super) fn observe_progress(&mut self, receipts: &[Receipt], cx: &mut Context<Self>) {
        let mut activity = if self.progress_drag() {
            Activity::Interrupted
        } else if self.player.state().ab_loop != AbLoop::Off {
            Activity::Looping
        } else {
            Activity::Playback
        };
        let now = Instant::now();
        if self.observe_folder(receipts, activity, now) {
            activity = Activity::Interrupted;
        }
        let Some(target) = self.current_progress() else {
            return;
        };
        let Some(media) = self.media.as_ref().filter(|p| p.id() == target.load) else {
            return;
        };
        let Some(track) = &mut self.tracking else {
            return;
        };
        for receipt in receipts {
            track.receipt(
                &self.player,
                target,
                receipt.command(),
                matches!(receipt, Receipt::Applied(_)),
            );
        }
        let save = track.observe(&mut self.player, target, activity, now, |cmd| {
            media.send(cmd).is_ok()
        });
        self.save_progress(save, self.player.state().ended, cx);
    }

    pub(super) fn checkpoint_progress(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.current_progress() else {
            return;
        };
        let save = self
            .tracking
            .as_ref()
            .and_then(|track| track.checkpoint(&self.player, target, true));
        self.save_progress(save, true, cx);
    }

    pub(super) fn finish_progress(&mut self, cx: &mut Context<Self>) {
        if let Some(target) = self.current_progress() {
            let save = self
                .tracking
                .take()
                .and_then(|track| track.finish(&self.player, target));
            self.save_progress(save, true, cx);
        }
        self.reset_progress();
    }

    fn save_progress(
        &mut self,
        save: Option<Checkpoint>,
        final_save: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(save) = save else {
            return;
        };
        let previous = self.retiring.take();
        let recent = self
            .recent
            .take()
            .filter(|(_, path)| path.is_absolute())
            .and_then(|(media, path)| Some((media, path.to_str()?.to_owned())))
            .zip(self.profile.clone());
        let target = self.target;
        // Keep the receipt alive through native destruction and app quit.
        // The task only waits for the profile worker on the foreground loop.
        let task = cx.spawn(async move |view, cx| {
            let prior = match previous {
                Some(task) => task.await,
                None => Ok(()),
            };
            let outcome = save.await;
            if outcome.is_ok()
                && let Some(((media, path), client)) = recent
            {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |time| time.as_millis() as u64);
                let key = format!(
                    "{}/{}/{}",
                    media.profile.0, media.content.0, media.revision.0
                );
                let write = client
                    .submit_wait(move |db| db.touch_recent(db.session_id(), &key, &path, now))
                    .await;
                if let Ok(write) = write {
                    let _ = write.recv().await;
                }
            }
            if outcome == Ok(true) {
                let _ = view.update(cx, |view, cx| {
                    if view.current_progress() == target && !view.resume_choices().is_empty() {
                        view.message = Some(view.resume_notice());
                        cx.notify();
                    }
                });
            }
            if outcome.is_err() {
                let closed = view
                    .update(cx, |view, cx| {
                        if view.target == target {
                            view.message = Some("无法保存续播进度，请检查资料目录");
                            cx.notify();
                        }
                        view.player.phase() == Phase::Closed
                    })
                    .unwrap_or(true);
                // A busy periodic write can still be followed by a successful
                // final checkpoint, which waits for admission to the writer.
                if closed && final_save {
                    return Err(iris_media::Error::Worker);
                }
            }
            prior
        });
        self.retiring = Some(task.shared());
    }
}

impl Desktop {
    fn resume_notice(&self) -> &'static str {
        self.appearance.label(
            "已保留多个进度，可在命令面板搜索“选择续播位置”。",
            "Multiple positions retained. Search Commands for “Use resume position”.",
        )
    }

    pub(super) fn resume_choices(&self) -> Vec<Choice> {
        if self.choosing || self.reference_mode().preview() || self.source_playback.is_some() {
            return Vec::new();
        }
        let Some(target) = self
            .current_progress()
            .filter(|target| self.command_owner() == Some(target.load))
        else {
            return Vec::new();
        };
        self.tracking
            .as_ref()
            .map(|track| track.resume_choices(&self.player, target))
            .unwrap_or_default()
    }

    pub(super) fn review_resume(&self, choice: Choice) -> Option<(Resolution, String)> {
        if !self.resume_choices().contains(&choice) {
            return None;
        }
        let review = self.tracking.as_ref()?.review_choice(
            &self.player,
            self.current_progress()?,
            choice,
        )?;
        let a = self.appearance;
        let labels = review
            .positions()
            .map(|item| {
                let prefix = if item == choice { "→ " } else { "   " };
                format!("{prefix}{}", item.label(a.english()))
            })
            .collect::<Vec<_>>()
            .join("\n");
        let detail = a.label(
            "无法确定哪个进度较新。确认后跳到箭头所示的位置。播放器确认定位后，以实际落点替换所有候选，保留本片的实播足迹。取消则保留全部候选。",
            "These positions have no known order. Apply to seek to the arrow. Once the player confirms the seek, its actual position replaces all choices. Watched intervals are kept. Cancel to keep all choices.",
        );
        Some((review, format!("{detail}\n\n{labels}")))
    }

    pub(super) fn apply_resume(&mut self, review: Resolution, cx: &mut Context<Self>) {
        let Some(target) = self.current_progress() else {
            return;
        };
        let choice = review.choice();
        if !self.resume_choices().contains(&choice)
            || !self
                .tracking
                .as_ref()
                .is_some_and(|t| t.accepts_resolution(&self.player, target, &review))
            || self.modal_open()
        {
            self.message = Some(self.appearance.label(
                "候选已变化，请重新核对续播位置。",
                "Resume choices changed. Review them again.",
            ));
            cx.notify();
            return;
        }
        self.perform(Action::Seek(choice.position()), cx);
        if !self
            .tracking
            .as_mut()
            .is_some_and(|t| t.bind_resolution(&self.player, target, review))
        {
            self.message = Some(self.appearance.label(
                "定位尚未提交，已保留候选。",
                "Seek not submitted. Positions kept.",
            ));
            cx.notify();
        }
    }
}
