use super::{
    Capability, Command, Contribution, Desktop, Invocation, Mode, Scene, Target, transcription,
};
use gpui::{Context, Window};
use iris_app::{
    Action, AudioTrack, Receipt,
    shortcuts::{
        Chord, Focus,
        extension::{Availability, Status},
    },
};
use iris_plugin_host::{
    grants::Scope,
    highlights::{Clock, Generation, Highlights, Id, Playback},
};
use std::{
    rc::Rc,
    time::{Duration, Instant},
};

impl Desktop {
    pub(super) fn study_scene(&self, entry: &Contribution) -> Option<Scene> {
        let target = self.current_progress()?;
        let state = self.player.state();
        if target != entry.target
            || self.subtitle_owner() != Some(target.load)
            || self.command_owner() != Some(target.load)
            || state.still_image
        {
            return None;
        }
        let Scope::Normal { media, view, .. } = entry.auth.scope() else {
            return None;
        };
        let duration_ms = u64::try_from(state.duration?.as_millis())
            .ok()
            .filter(|v| *v != 0)?;
        Some(Scene {
            key: target.media,
            generation: Generation {
                media: Id(media),
                seek: Id(self.study.seek),
                context: Id(view),
            },
            duration_ms,
            live: false,
        })
    }

    pub(super) fn study_peaks(&self, entry: &Contribution, cx: &Context<Self>) -> bool {
        let Some(now) = self.study_scene(entry) else {
            return false;
        };
        self.timeline
            .highlights
            .as_ref()
            .is_some_and(|(load, old, h)| {
                *load == entry.target.load
                    && old.key == now.key
                    && h.has_peaks()
                    && self
                        .plugin_center
                        .read(cx)
                        .inspect(|idx, s| h.samples_if_current(idx, s, now).is_some())
                        == Some(true)
            })
    }

    pub(in crate::ui) fn study_allowed(&self, cmd: Command, cx: &Context<Self>) -> bool {
        self.study.entry.as_ref().is_some_and(|e| {
            e.mode == Mode::Highlight(cmd) && e.live(self, cx) && self.study_peaks(e, cx)
        })
    }

    pub(in crate::ui) fn study_status(&self, cmd: Command, cx: &Context<Self>) -> Status {
        let current = match self
            .study
            .entry
            .as_ref()
            .filter(|e| e.mode == Mode::Highlight(cmd))
        {
            None => Availability::Missing,
            Some(e) if !e.live(self, cx) => Availability::Disabled,
            Some(e) if !self.study_peaks(e, cx) => Availability::Locked,
            Some(e) => Availability::Ready(e.auth.owner()),
        };
        self.study
            .bindings
            .status(&self.keymap, cmd, self.shortcut_content(), current)
    }

    pub(in crate::ui) fn study_shortcut(
        &mut self,
        focus: Focus,
        key: &Chord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(entry) = self.study.entry.as_ref() else {
            return false;
        };
        let Some(cmd) = self.study.bindings.resolve(
            &self.keymap,
            self.shortcut_content(),
            focus,
            key,
            entry.auth.owner(),
        ) else {
            return false;
        };
        self.study_command(cmd, window, cx)
    }

    pub(in crate::ui) fn study_command(
        &mut self,
        cmd: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.modal_open()
            || self.choosing
            || !super::foreground(window)
            || !self.study_allowed(cmd, cx)
        {
            return false;
        }
        if cmd == Command::NoteHighlight {
            return self.begin_study(window, cx);
        }
        let Some(entry) = self.study.entry.clone() else {
            return false;
        };
        let Some(scene) = self.study_scene(&entry) else {
            return false;
        };
        let Some((load, _, mut highlights)) = self.timeline.highlights.take() else {
            return false;
        };
        let clock = self.study_clock(false);
        let mut actions = Vec::new();
        let result = entry.call(self, Capability::ControlPlayback, cx, |host, b| {
            let event = Invocation::begin(host, b, Instant::now() + Duration::from_secs(3))?;
            highlights.command(host, event, scene, cmd.id(), clock, |a| {
                actions.push(a);
                true
            })
        });
        self.timeline.highlights = Some((load, scene, highlights));
        self.study.pending_seek = None;
        match result {
            Ok(Playback::Jumped) => self.perform_study(actions, cx),
            Ok(Playback::LastPeak) => {
                self.message = Some("已到最后一个高能点。");
                cx.notify();
                true
            }
            Ok(Playback::Stopped) => {
                self.message = Some("已退出高能片段连播。");
                cx.notify();
                true
            }
            _ => {
                self.message = Some("当前片段或授权已改变，请刷新。");
                cx.notify();
                false
            }
        }
    }

    fn perform_study(&mut self, actions: Vec<Action>, cx: &mut Context<Self>) -> bool {
        for action in actions {
            if self.choosing || self.modal_open() {
                self.stop_study_sequence();
                return false;
            }
            self.study.own_action = Some(action);
            self.perform(action, cx);
            if self.study.own_action.take().is_some() {
                self.stop_study_sequence();
                self.message = Some("播放器没有接受定位或播放操作，已停止连播。");
                cx.notify();
                return false;
            }
        }
        true
    }

    fn stop_study_sequence(&mut self) {
        self.study.pending_seek = None;
        if let Some((_, _, h)) = &mut self.timeline.highlights {
            h.stop_sequence();
        }
    }

    /// Called on the submission path only after the existing player accepted
    /// a real request. An old seek receipt is not an acknowledgement for a new one.
    pub(in crate::ui) fn study_seek(&mut self, command: iris_app::Command) {
        let action = command.action();
        let own = self.study.own_action == Some(action);
        if own {
            self.study.own_action = None
        }
        if matches!(
            action,
            Action::Seek(_)
                | Action::SeekBy(_)
                | Action::FrameBack
                | Action::FrameForward
                | Action::NextChapter
                | Action::PrevChapter
                | Action::Replay
                | Action::CycleAudio
                | Action::SelectAudio(_)
        ) {
            self.study.seek = self.study.seek.saturating_add(1);
            if own {
                self.study.pending_seek = Some(command);
            } else {
                self.stop_study_sequence();
            }
        }
    }

    fn study_clock(&self, settled: bool) -> Clock {
        let state = self.player.state();
        Clock {
            position_ms: state
                .timeline_position()
                .as_millis()
                .try_into()
                .unwrap_or(u64::MAX),
            paused: state.paused || state.ended,
            settled,
            ..Clock::default()
        }
    }

    pub(in crate::ui) fn study_tick(&mut self, receipts: &[Receipt], cx: &mut Context<Self>) {
        let current_track = self.player.state().audio;
        if self
            .study
            .audio_track
            .is_some_and(|previous| Some(previous) != current_track)
        {
            self.timeline.highlights = None;
            self.study.audio_track = None;
            self.study.pending_seek = None;
        }
        if let Some(panel) = self.study.panel.as_mut()
            && observe_study_transcription_tick(&mut panel.transcription, current_track, receipts)
        {
            panel.status = "音轨已切换，原本地转写任务已取消。";
        }
        if !self
            .timeline
            .highlights
            .as_ref()
            .is_some_and(|(_, _, h)| h.playing())
        {
            return;
        }
        let Some(entry) = self.study.entry.clone() else {
            self.stop_study_sequence();
            return;
        };
        let Some(scene) = self.study_scene(&entry).filter(|_| entry.live(self, cx)) else {
            self.stop_study_sequence();
            return;
        };
        if self.modal_open() || self.choosing {
            self.stop_study_sequence();
            return;
        }
        let mut settled = false;
        for receipt in receipts {
            if Some(receipt.command()) == self.study.pending_seek {
                self.study.pending_seek = None;
                if matches!(receipt, Receipt::Rejected(_)) {
                    self.stop_study_sequence();
                    return;
                }
                settled = true;
            }
        }
        let clock = self.study_clock(settled);
        let Some((load, _, mut h)) = self.timeline.highlights.take() else {
            return;
        };
        let mut actions = Vec::new();
        let result = entry.call(self, Capability::ControlPlayback, cx, |host, _| {
            Ok(h.tick(host, scene, clock, |a| {
                actions.push(a);
                true
            }))
        });
        if result.is_err() {
            h.stop_sequence();
        }
        self.timeline.highlights = Some((load, scene, h));
        self.perform_study(actions, cx);
    }

    pub(super) fn scan_audio(
        &mut self,
        entry: Rc<Contribution>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(scene) = self.study_scene(&entry) else {
            return;
        };
        let state = self.player.state();
        let Some(track) = state
            .audio
            .filter(|track| track.ordinal == 1 && track.count == 1)
        else {
            self.study_done("请选择只有一条可用音轨的本地 PCM WAV。", window, cx);
            return;
        };
        let Some(profile) = self.profile.clone() else {
            self.study_done(super::CHANGED, window, cx);
            return;
        };
        let Some(guard) = self.study_guard(&entry, Capability::ReadMediaAudio, cx) else {
            self.revoke_study(window, cx);
            return;
        };
        let start = state.position.as_millis() as u64;
        self.study_pending(&guard, "正在分析当前位置起最多 15 秒的声音。", window, cx);
        cx.spawn_in(window, async move |weak, cx| {
            let worker = guard.clone();
            let target = entry.target;
            let result = cx
                .background_executor()
                .spawn(async move {
                    read_levels(&profile, target, start, scene.duration_ms, &worker).await
                })
                .await;
            let _ = weak.update_in(cx, |view, window, cx| {
                if !view.study_current(&guard, window, cx) {
                    return;
                }
                let valid = view.study_scene(&entry) == Some(scene)
                    && view.player.state().audio == Some(track);
                let success = valid
                    && result.is_some_and(|levels| {
                        let mut h = Highlights::default();
                        let ok = entry
                            .call(view, Capability::ReadMediaAudio, cx, |host, b| {
                                let event = Invocation::begin(
                                    host,
                                    b,
                                    Instant::now() + Duration::from_secs(2),
                                )?;
                                h.levels(host, event, scene, &levels)
                            })
                            .is_ok();
                        let found = ok && h.has_peaks();
                        if ok {
                            view.study.audio_track = Some(track);
                            view.timeline.highlights = Some((target.load, scene, h));
                        }
                        found
                    });
                view.study_done(
                    if success {
                        "已找到高能片段，可以定位或记入笔记。"
                    } else if valid {
                        "这段声音没有明显峰值，或不支持此文件。仅分析本地 16 位 PCM WAV。"
                    } else {
                        "定位、音轨或授权已更改，未使用分析结果。"
                    },
                    window,
                    cx,
                );
            });
        })
        .detach();
    }
}

/// Apply live playback receipts and audio-track observations to the study
/// panel's local transcription controller. Seek and playback speed changes keep
/// an active task running when the audio track identity is unchanged, while any
/// track switch or track-list reorder bumps `TrackGeneration` and cancels
/// in-flight work cleanly. Returns `true` when an active task was interrupted.
pub(super) fn observe_study_transcription_tick(
    controller: &mut transcription::Controller,
    current_track: Option<AudioTrack>,
    receipts: &[Receipt],
) -> bool {
    let was_active = matches!(
        controller.phase(),
        transcription::Phase::Running | transcription::Phase::Paused
    );
    let seek_or_speed = receipts.iter().any(|receipt| {
        matches!(
            receipt.command().action(),
            Action::Seek(_)
                | Action::SeekBy(_)
                | Action::FrameBack
                | Action::FrameForward
                | Action::NextChapter
                | Action::PrevChapter
                | Action::Replay
                | Action::SpeedPercent(_)
        )
    });
    if seek_or_speed {
        let still_active = controller.observe_playback_seek_or_speed(current_track);
        was_active && !still_active
    } else {
        controller.reset_on_track_change(current_track)
    }
}

async fn read_levels(
    profile: &crate::profile::ProfileClient,
    target: Target,
    start: u64,
    duration: u64,
    guard: &super::work::Guard,
) -> Option<Vec<(u64, f32)>> {
    use iris_base::fs_util::{FileStamp, open_regular_file};
    use iris_data::library::LibraryIndex;
    use iris_plugin_host::highlights::Location;
    let session = target.session;
    let source = profile
        .submit(move |db| {
            (db.session_id() == session)
                .then(|| LibraryIndex::open(db).ok())
                .flatten()
        })
        .ok()?
        .recv()
        .await
        .ok()??;
    if !guard.active() {
        return None;
    }
    let entry = source.view().get(target.media).filter(|e| e.available)?;
    let Location::Local(file) = &entry.location else {
        return None;
    };
    if !file.path.extension()?.to_str()?.eq_ignore_ascii_case("wav") {
        return None;
    }
    let before = FileStamp::read(&file.path).ok()??;
    let selected = source.resolve_local(&file.path, &guard.stop).ok()??;
    let mut stream = open_regular_file(&file.path).ok()??;
    let levels = super::audio::levels(&mut stream, start, duration, || guard.active())?;
    FileStamp::verify(&file.path, Some(&before)).ok()?;
    let key = profile
        .submit(move |db| selected.confirm(db))
        .ok()?
        .recv()
        .await
        .ok()?
        .ok()?;
    (key == target.media && guard.active()).then_some(levels)
}
