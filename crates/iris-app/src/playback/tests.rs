//! Fast zero-libmpv unit tests for [`super::PlaybackOrchestrator`], [`super::PendingSubtitles`],
//! GPU reset recovery predicates, sleep/NowPlaying targets, fixed event sequences, and
//! [`super::WindowShutdownCoordinator`] two-phase teardown ordering.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::Result;
use iris_core::keymap::HeldKey;
use iris_core::library::Kind;
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::player::{
    AspectMode, AudioDevice, Chapter, Command, MediaStats, PlaybackState, PlayerActionError,
    ScreenshotCompletion, SessionEvent, SubtitleSlot, Track, TrackKind,
};
use iris_core::settings::{
    AssOverride, AudioChannelsMode, AudioEqPreset, BOOST_MAX_VOLUME, DEFAULT_MAX_VOLUME,
    DeinterlaceMode, OnEof, PhotoDefault, Settings, SpeedStep, VideoEqProfile,
};

use super::{
    CompletedScreenshot, EofOutcome, EqChannel, MediaKeyInput, MediaKeyOutcome, NowPlayingSnapshot,
    PendingSubtitle, PendingSubtitles, PlaybackClaimState, PlaybackDomainChanges,
    PlaybackOrchestrator, STATS_REFRESH_INTERVAL, SessionPort, SubtitleFlushOutcome,
    VOLUME_ANNOUNCE_WINDOW, WindowShutdownCoordinator, is_actively_playing,
    should_prevent_display_sleep, should_recover_after_gpu_reset,
};
use crate::{OpenBatchPlan, OpenMediaBatchAction, plan_open_paths};

fn test_track(
    kind: TrackKind,
    id: i64,
    title: &str,
    lang: &str,
    codec: &str,
    selected: bool,
) -> Track {
    Track {
        kind,
        id,
        title: title.into(),
        lang: lang.into(),
        codec: codec.into(),
        selected,
        external: false,
        external_path: None,
        is_text_codec: kind == TrackKind::Sub,
    }
}

struct FakeSession {
    state: PlaybackState,
    loaded: bool,
    seekable: Option<bool>,
    kind: Option<Kind>,
    local_path: Option<PathBuf>,
    uri: Option<String>,
    title: Option<String>,
    share_identity: bool,
    display_size: (i64, i64),
    display_rotation: u16,
    tracks: Vec<Track>,
    stats: MediaStats,
    full_refreshes: Cell<usize>,
    flushed_deferred: usize,
    recovered: Vec<(f64, [f64; 2])>,
    commands: Vec<String>,
    fail_next: Option<PlayerActionError>,
    fail_subtitle_name: Option<String>,
    failed: bool,
    overflow_load_result: Option<bool>,
    overflow_at_eof: bool,
    overflow_paused: Option<bool>,
    overflow_duration: Option<f64>,
    deferred_tracks: Option<Vec<Track>>,
    async_pause: bool,
    shutdowns: Cell<usize>,
    next_screenshot_id: u64,
    pending_screenshots: Vec<(u64, PathBuf)>,
    completed_screenshots: Vec<ScreenshotCompletion>,
}

impl Default for FakeSession {
    fn default() -> Self {
        Self {
            state: PlaybackState {
                duration: 180.0,
                time_pos: 20.0,
                volume: 80.0,
                speed: 1.0,
                subs_visible: true,
                hwdec: "d3d11va".into(),
                ..Default::default()
            },
            loaded: true,
            seekable: None,
            kind: Some(Kind::Video),
            local_path: None,
            uri: None,
            title: Some("Sample Episode".into()),
            share_identity: true,
            display_size: (1920, 1080),
            display_rotation: 0,
            tracks: Vec::new(),
            stats: MediaStats {
                video_codec: "hevc".into(),
                dropped_frames: Some(0),
                ..Default::default()
            },
            full_refreshes: Cell::new(0),
            flushed_deferred: 0,
            recovered: Vec::new(),
            commands: Vec::new(),
            fail_next: None,
            fail_subtitle_name: None,
            failed: false,
            overflow_load_result: None,
            overflow_at_eof: false,
            overflow_paused: None,
            overflow_duration: None,
            deferred_tracks: None,
            async_pause: false,
            shutdowns: Cell::new(0),
            next_screenshot_id: 0,
            pending_screenshots: Vec::new(),
            completed_screenshots: Vec::new(),
        }
    }
}

impl PlaybackOrchestrator<FakeSession> {
    #[track_caller]
    fn arm_seek_hold(&mut self, key: &str) -> u64 {
        match self.on_seek_forward_key_down(true, Some(HeldKey::bare(key))) {
            super::SpeedBoostInputOutcome::ArmRightHoldTimer { token } => token,
            other => panic!("expected ArmRightHoldTimer for {key}, got {other:?}"),
        }
    }

    // Normal session updates with no pending load, scope release or scrub.
    #[track_caller]
    fn session_events(
        &mut self,
        events: Vec<SessionEvent>,
        now: Instant,
    ) -> super::PlaybackEventReport {
        self.process_session_updates(events, false, false, false, OnEof::Pause, now)
    }
}

impl SessionPort for FakeSession {
    type Update = SessionEvent;

    fn coalesce_updates(batch: Vec<SessionEvent>) -> Vec<SessionEvent> {
        batch
    }

    fn state(&self) -> &PlaybackState {
        &self.state
    }

    fn is_loaded(&self) -> bool {
        self.loaded
    }

    fn seekable(&self) -> Option<bool> {
        self.seekable
    }

    fn kind(&self) -> Option<Kind> {
        self.kind
    }

    fn is_failed(&self) -> bool {
        self.failed
    }

    fn current(&self) -> Option<&Path> {
        self.local_path.as_deref()
    }

    fn current_uri(&self) -> Option<&str> {
        self.uri.as_deref()
    }

    fn current_media_uri(&self) -> Option<MediaUri> {
        self.local_path.clone().map(MediaUri::Local)
    }

    fn current_title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    fn may_share_current_identity(&self) -> bool {
        self.share_identity
    }

    fn display_size(&self) -> (i64, i64) {
        self.display_size
    }

    fn display_rotation(&self) -> u16 {
        self.display_rotation
    }

    fn display_flips(&self) -> (bool, bool) {
        if self.display_rotation % 180 == 90 {
            (self.state.vflip, self.state.hflip)
        } else {
            (self.state.hflip, self.state.vflip)
        }
    }

    fn tracks_of(&self, kind: TrackKind) -> impl Iterator<Item = &Track> {
        self.tracks.iter().filter(move |t| t.kind == kind)
    }

    fn media_stats(&self) -> MediaStats {
        self.full_refreshes.set(self.full_refreshes.get() + 1);
        self.stats.clone()
    }

    fn refresh_dynamic_stats(&self, stats: &mut MediaStats) {
        stats.dropped_frames = Some(stats.dropped_frames.unwrap_or(0) + 1);
    }

    fn apply_update<'a>(&mut self, ev: &'a SessionEvent) -> Option<&'a SessionEvent> {
        self.state.observe_transport(ev);
        match ev {
            SessionEvent::Loaded => {
                self.loaded = true;
                self.state.ended = false;
            }
            SessionEvent::QueueOverflow => {
                if let Some(loaded) = self.overflow_load_result.take() {
                    self.loaded = loaded;
                    self.failed = !loaded;
                }
                if let Some(duration) = self.overflow_duration.take() {
                    self.state.duration = duration;
                }
                if let Some(paused) = self.overflow_paused.take() {
                    self.state.paused = paused;
                }
                if self.overflow_at_eof {
                    self.state.ended = true;
                    self.state.paused = true;
                }
            }
            SessionEvent::Seekable(value) => self.seekable = Some(*value),
            SessionEvent::Paused(p) => self.state.paused = *p,
            SessionEvent::Speed(s) => self.state.speed = *s,
            SessionEvent::Position(t) => self.state.time_pos = *t,
            SessionEvent::Duration(d) => self.state.duration = *d,
            SessionEvent::CacheEnd(c) => self.state.cache_end = *c,
            SessionEvent::Volume(v) => self.state.volume = *v,
            SessionEvent::Buffering(b) => self.state.buffering = *b,
            SessionEvent::Ended(e) => self.state.ended = *e,
            SessionEvent::Audio(raw_id) => {
                let target = raw_id.parse::<i64>().ok();
                for t in &mut self.tracks {
                    if t.kind == TrackKind::Audio {
                        t.selected = Some(t.id) == target;
                    }
                }
            }
            SessionEvent::SubtitleTrack(raw_id) => {
                let target = raw_id.parse::<i64>().ok();
                for t in &mut self.tracks {
                    if t.kind == TrackKind::Sub {
                        t.selected = Some(t.id) == target;
                    }
                }
            }
            SessionEvent::SecondarySubtitleTrack(raw_id) => {
                if raw_id == "no" {
                    self.state.secondary_sub.clear();
                } else {
                    self.state.secondary_sub.clone_from(raw_id);
                }
            }
            SessionEvent::SecondarySubtitles(vis) => self.state.secondary_subs_visible = *vis,
            SessionEvent::AudioDelay(d) => self.state.audio_delay = *d,
            SessionEvent::SubPos(pos) => self.state.sub_pos = *pos,
            SessionEvent::SecondarySubPos(pos) => self.state.secondary_sub_pos = *pos,
            SessionEvent::CommandReply { id, error } => {
                if let Some(pos) = self
                    .pending_screenshots
                    .iter()
                    .position(|(rid, _)| rid == id)
                {
                    let (rid, path) = self.pending_screenshots.remove(pos);
                    self.completed_screenshots.push(ScreenshotCompletion {
                        id: rid,
                        path,
                        error: (*error < 0).then_some(*error),
                    });
                }
            }
            _ => {}
        }
        Some(ev)
    }

    fn flush_deferred(&mut self) {
        self.flushed_deferred += 1;
        if let Some(tracks) = self.deferred_tracks.take() {
            self.tracks = tracks;
        }
    }

    fn execute(&mut self, command: Command) -> Result<iris_core::player::TransportEffect> {
        if let Some(err) = self.fail_next.take() {
            return Err(anyhow::Error::new(err));
        }
        match &command {
            Command::CycleAbLoop => self.commands.push("CycleAbLoop".into()),
            Command::SetAbLoop { start, end } => {
                self.commands
                    .push(format!("SetAbLoop({start:.3},{end:.3})"));
            }
            Command::ClearAbLoop => self.commands.push("ClearAbLoop".into()),
            Command::TogglePlayback => {
                if !self.async_pause {
                    self.state.paused = !self.state.paused;
                    self.state.ended = false;
                }
                self.commands.push("TogglePlayback".into());
            }
            Command::SetPaused(p) => {
                if !self.async_pause {
                    self.state.paused = *p;
                    if !*p {
                        self.state.ended = false;
                    }
                }
                self.commands.push(format!("SetPaused({p})"));
            }
            Command::SeekRelative(d) => self.commands.push(format!("SeekRelative({d})")),
            Command::SeekAbsolute(s) => self.commands.push(format!("SeekAbsolute({s})")),
            Command::FrameStep if self.kind != Some(Kind::Video) => {
                return Ok(iris_core::player::TransportEffect::None);
            }
            Command::FrameStep => self.commands.push("FrameStep".into()),
            Command::FrameBackStep => self.commands.push("FrameBackStep".into()),
            Command::VolumeBy(d) => {
                self.state.volume = (self.state.volume + d).clamp(0., 100.);
                self.commands.push(format!("VolumeBy({d})"));
            }
            Command::SetMute(muted) => {
                self.state.muted = *muted;
                self.commands.push(format!("SetMute({muted})"));
            }
            Command::ToggleMute => {
                self.state.muted = !self.state.muted;
                self.commands.push("ToggleMute".into());
            }
            Command::SetSpeed(s) => {
                self.state.speed = *s;
                self.commands.push(format!("SetSpeed({s:.2})"));
            }
            Command::SetLoop(on) => {
                self.state.loop_file = *on;
                self.commands.push(format!("SetLoop({on})"));
            }
            Command::SetSubVisibility(visible) => {
                self.state.subs_visible = *visible;
                self.commands.push(format!("SetSubVisibility({visible})"));
            }
            Command::ToggleSubtitles => {
                let has_primary = self
                    .state
                    .tracks
                    .iter()
                    .any(|tr| tr.kind == TrackKind::Sub && tr.selected);
                let has_secondary = !self.state.secondary_sub.is_empty();
                let next = if has_primary || has_secondary {
                    let primary_on = has_primary && self.state.subs_visible;
                    let secondary_on = has_secondary && self.state.secondary_subs_visible;
                    !(primary_on || secondary_on)
                } else {
                    !self.state.subs_visible
                };
                self.state.subs_visible = next;
                self.state.secondary_subs_visible = next;
                self.commands.push("ToggleSubtitles".into());
            }
            Command::NextSubtitle => {
                self.state.subs_visible = true;
                self.commands.push("NextSubtitle".into());
            }
            Command::SubSeekNext => self.commands.push("SubSeekNext".into()),
            Command::SubSeekPrev => self.commands.push("SubSeekPrev".into()),
            Command::SetSubDelay(d) => {
                self.state.sub_delay = *d;
                self.commands.push(format!("SetSubDelay({d:.2})"));
            }
            Command::NextAudio => self.commands.push("NextAudio".into()),
            Command::NextChapter => self.commands.push("NextChapter".into()),
            Command::PrevChapter => self.commands.push("PrevChapter".into()),
            Command::SetAspect(a) => {
                self.state.aspect = *a;
                self.commands.push(format!("SetAspect({a:?})"));
            }
            Command::RotateMedia(deg) => {
                let next = (i64::from(self.display_rotation) + *deg).rem_euclid(360);
                self.display_rotation = next as u16;
                self.commands.push(format!("RotateMedia({deg})"));
            }
            Command::ToggleHFlip => {
                if self.display_rotation % 180 == 90 {
                    self.state.vflip = !self.state.vflip;
                } else {
                    self.state.hflip = !self.state.hflip;
                }
                self.commands.push("ToggleHFlip".into());
            }
            Command::ToggleVFlip => {
                if self.display_rotation % 180 == 90 {
                    self.state.hflip = !self.state.hflip;
                } else {
                    self.state.vflip = !self.state.vflip;
                }
                self.commands.push("ToggleVFlip".into());
            }
            Command::LoadSubtitle { path, slot } => {
                if let Some(bad) = &self.fail_subtitle_name
                    && path.to_string_lossy().contains(bad)
                {
                    return Err(anyhow::Error::new(PlayerActionError::SubtitleFileNotFound));
                }
                self.commands.push(format!(
                    "LoadSubtitle({}, {slot:?})",
                    path.file_name().unwrap().to_string_lossy(),
                ));
            }
            Command::SetVolume(v) => {
                self.state.volume = v.clamp(0., self.state.max_volume.max(DEFAULT_MAX_VOLUME));
                if self.state.volume > 0. && self.state.muted {
                    self.state.muted = false;
                }
                self.commands.push(format!("SetVolume({v})"));
            }
            Command::SetVideoEq {
                brightness,
                contrast,
                saturation,
                gamma,
            } => {
                self.state.eq_brightness = *brightness;
                self.state.eq_contrast = *contrast;
                self.state.eq_saturation = *saturation;
                self.state.eq_gamma = *gamma;
                self.commands.push(format!(
                    "SetVideoEq({brightness},{contrast},{saturation},{gamma})"
                ));
            }
            Command::ApplyVideoEqProfile(profile) => {
                let (b, c, s, g) = profile.eq_values();
                self.state.eq_brightness = b;
                self.state.eq_contrast = c;
                self.state.eq_saturation = s;
                self.state.eq_gamma = g;
                self.commands
                    .push(format!("ApplyVideoEqProfile({profile:?})"));
            }
            Command::ResetVideoEq => self.commands.push("ResetVideoEq".into()),
            Command::SelectChapter(i) => self.commands.push(format!("SelectChapter({i})")),
            Command::SelectSubtitle(id) => {
                if id.is_some() {
                    self.state.subs_visible = true;
                }
                for tr in &mut self.state.tracks {
                    if tr.kind == TrackKind::Sub {
                        tr.selected = Some(tr.id) == *id;
                    }
                }
                self.commands.push(format!("SelectSubtitle({id:?})"));
            }
            Command::SelectSecondarySubtitle(id) => {
                self.state.secondary_sub = id.map(|v| v.to_string()).unwrap_or_default();
                self.commands
                    .push(format!("SelectSecondarySubtitle({id:?})"));
            }
            Command::ToggleSecondarySubtitles => {
                self.state.secondary_subs_visible = !self.state.secondary_subs_visible;
                self.commands.push("ToggleSecondarySubtitles".into());
            }
            Command::SetSubPos(pos) => {
                self.state.sub_pos = *pos;
                self.commands.push(format!("SetSubPos({pos})"));
            }
            Command::SetSecondarySubPos(pos) => {
                self.state.secondary_sub_pos = *pos;
                self.commands.push(format!("SetSecondarySubPos({pos})"));
            }
            Command::SelectAudio(id) => self.commands.push(format!("SelectAudio({id:?})")),
            Command::SetAudioDelay(d) => {
                self.state.audio_delay = *d;
                self.commands.push(format!("SetAudioDelay({d:.2})"));
            }
            Command::AudioDelayBy(d) => {
                self.state.audio_delay =
                    (((self.state.audio_delay + d) * 100.).round() / 100.).clamp(-10., 10.);
                self.commands.push(format!("AudioDelayBy({d:.2})"));
            }
            Command::SetVolumeBoost(en) => {
                self.state.max_volume = if *en {
                    BOOST_MAX_VOLUME
                } else {
                    DEFAULT_MAX_VOLUME
                };
                if !*en && self.state.volume > DEFAULT_MAX_VOLUME {
                    self.state.volume = DEFAULT_MAX_VOLUME;
                }
                self.commands.push(format!("SetVolumeBoost({en})"));
            }
            Command::SetAudioPitchCorrection(en) => {
                self.commands.push(format!("SetAudioPitchCorrection({en})"));
            }
            Command::SetDeinterlace(mode) => {
                self.state.deinterlace = *mode;
                self.commands.push(format!("SetDeinterlace({mode:?})"));
            }
            Command::SetAudioChannels(mode) => {
                self.state.audio_channels = *mode;
                self.commands.push(format!("SetAudioChannels({mode:?})"));
            }
            Command::SetAudioPassthrough(mode) => {
                self.state.audio_passthrough = *mode;
                self.commands.push(format!("SetAudioPassthrough({mode:?})"));
            }
            Command::SetAudioNormalizeDownmix(en) => {
                self.state.audio_normalize_downmix = *en;
                self.commands
                    .push(format!("SetAudioNormalizeDownmix({en})"));
            }
            Command::SetAudioDownmixLevels {
                center_db,
                surround_db,
                lfe_downmix,
            } => {
                self.state.audio_center_mix_db = *center_db;
                self.state.audio_surround_mix_db = *surround_db;
                self.state.audio_lfe_downmix = *lfe_downmix;
                self.commands.push(format!(
                    "SetAudioDownmixLevels({center_db:.1},{surround_db:.1},{lfe_downmix})"
                ));
            }
            Command::SetAudioGainDb(gain_db) => {
                self.state.audio_gain_db = *gain_db;
                self.commands.push(format!("SetAudioGainDb({gain_db:.1})"));
            }
            Command::SetAudioEqPreset(preset) => {
                self.state.audio_eq_preset = *preset;
                self.commands.push(format!("SetAudioEqPreset({preset:?})"));
            }
            Command::SetSubStyle {
                font,
                border_size,
                shadow_offset,
                back_opacity,
                ass_override,
            } => {
                self.commands.push(format!(
                    "SetSubStyle({font},{border_size:.1},{shadow_offset:.1},{back_opacity},{ass_override:?})"
                ));
            }
            Command::Screenshot { path, with_subs } => self.commands.push(format!(
                "Screenshot({}, {with_subs})",
                path.file_name().unwrap().to_string_lossy()
            )),
            _ => self.commands.push("Other".into()),
        }
        Ok(command.transport_effect())
    }

    fn recover_unloaded_after_gpu_reset(&mut self, _settings: &Settings, zoom: f64, pan: [f64; 2]) {
        self.recovered.push((zoom, pan));
    }

    fn request_screenshot(&mut self, path: PathBuf, with_subs: bool) -> Result<u64> {
        self.execute(Command::Screenshot {
            path: path.clone(),
            with_subs,
        })?;
        self.next_screenshot_id += 1;
        let id = self.next_screenshot_id;
        self.pending_screenshots.push((id, path));
        Ok(id)
    }

    fn take_completed_screenshots(&mut self) -> Vec<ScreenshotCompletion> {
        std::mem::take(&mut self.completed_screenshots)
    }

    fn stop(&mut self) -> Result<()> {
        self.loaded = false;
        self.commands.push("Stop".into());
        Ok(())
    }

    fn shutdown(&self) {
        self.shutdowns.set(self.shutdowns.get() + 1);
    }
}

#[test]
fn speed_ab_loop_seek_sub_delay_and_transform_actions_cover_success_and_failure_paths() {
    let t0 = Instant::now();
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), t0);

    // 1. Speed step up/down & reset
    let up = ctrl.step_speed(1);
    assert_eq!(up.osd.as_deref(), Some("倍速 · 1.25×"));
    assert!(up.error.is_none());
    let down = ctrl.step_speed(-1);
    assert_eq!(down.osd.as_deref(), Some("倍速 · 1.00×"));
    let rst = ctrl.reset_speed();
    assert_eq!(rst.osd.as_deref(), Some("倍速 · 1.00×"));

    // 2. Native A-B loop cycle & clear
    assert!(ctrl.cycle_ab_loop().error.is_none());
    assert!(ctrl.clear_ab_loop().error.is_none());
    assert!(ctrl.session().commands.contains(&"CycleAbLoop".to_owned()));
    assert!(ctrl.session().commands.contains(&"ClearAbLoop".to_owned()));

    // 3. Relative & large seek target clamping
    let back = ctrl.seek_relative_step(25.0, false);
    assert_eq!(back.osd.as_deref(), Some("-25s · 00:00"));
    let fwd_large = ctrl.seek_relative_large(30.0, true);
    assert_eq!(fwd_large.osd.as_deref(), Some("+120s · 02:20"));

    // 4. Subtitle delay steps preserve millisecond offsets without float drift
    for _ in 0..3 {
        let _ = ctrl.adjust_sub_delay(0.1);
    }
    assert_eq!(ctrl.session().state().sub_delay, 0.3);
    let back_delay = ctrl.adjust_sub_delay(-0.1);
    assert_eq!(back_delay.osd.as_deref(), Some("字幕偏移 · +0.2s"));
    assert_eq!(
        ctrl.reset_sub_delay().osd.as_deref(),
        Some("字幕偏移 · 0.0s")
    );

    ctrl.session_mut().state.sub_delay = 0.005;
    assert_eq!(
        ctrl.adjust_sub_delay(0.1).osd.as_deref(),
        Some("字幕偏移 · +0.105s")
    );
    assert_eq!(super::format_audio_delay(-0.0), "+0.00s");
    assert_eq!(super::format_audio_delay(0.015), "+0.015s");
    assert!(ctrl.adjust_sub_delay(f64::NAN).osd.is_none());
    assert_eq!(ctrl.session().state.sub_delay, 0.105);

    // 5. Empty track/chapter guards vs deferred OSD announcements
    assert_eq!(
        ctrl.cycle_subtitle_track().osd.as_deref(),
        Some("当前视频没有字幕轨")
    );
    assert_eq!(
        ctrl.seek_subtitle_cue(true).osd.as_deref(),
        Some("请先选择字幕轨道")
    );
    assert_eq!(
        ctrl.cycle_audio_track().osd.as_deref(),
        Some("当前媒体没有其他音轨")
    );
    assert_eq!(
        ctrl.step_chapter(true).osd.as_deref(),
        Some("当前媒体没有章节")
    );

    ctrl.session_mut().state.chapters = [Chapter {
        time: 0.0,
        title: "Intro".into(),
    }]
    .into();
    assert_eq!(ctrl.step_chapter(true).osd.as_deref(), Some("下一章节"));

    // 6. Rotation resets image view; display flip accounts for 90-degree rotation!
    let rot = ctrl.rotate_media(90, "顺时针旋转 90°");
    assert!(rot.reset_image_view);
    let flip_h = ctrl.flip_display_axis(true);
    assert_eq!(flip_h.osd.as_deref(), Some("水平镜像"));
    assert_eq!(flip_h.flip_pan_axis, Some(0));
    assert_eq!(ctrl.cycle_aspect().osd.as_deref(), Some("画面比例 · 16:9"));
    assert_eq!(ctrl.session().state().aspect, AspectMode::Ratio16x9);

    // 7. Command failure path surfaces `error` cleanly without mutating deferred announce flags
    ctrl.session_mut().fail_next = Some(PlayerActionError::NotSeekable);
    assert!(ctrl.adjust_volume_by(5.0, t0).is_err());
    assert!(ctrl.deferred_osd.volume.is_none());
}

#[test]
fn visual_actions_recheck_the_source_before_sending_or_announcing_any_command() {
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), Instant::now());
    // A valid selection in an open palette can outlive the source it was built for.
    assert!(ctrl.can_rotate_or_flip());
    ctrl.session_mut().fail_next = Some(PlayerActionError::NotSeekable);
    for (kind, failed) in [
        (None, false),
        (Some(Kind::Audio), false),
        (Some(Kind::Video), true),
    ] {
        ctrl.session_mut().kind = kind;
        ctrl.session_mut().failed = failed;
        assert!(!ctrl.can_rotate_or_flip());
        for outcome in [
            ctrl.rotate_media(90, "Rotate"),
            ctrl.rotate_media(-90, "Rotate"),
            ctrl.flip_display_axis(true),
            ctrl.flip_display_axis(false),
        ] {
            assert!(outcome.error.is_none());
            assert!(outcome.osd.is_none());
            assert!(!outcome.reset_image_view);
            assert_eq!(outcome.flip_pan_axis, None);
        }
        assert!(ctrl.session().commands.is_empty());
        assert!(ctrl.session().fail_next.is_some());
    }
}

#[test]
fn photo_repeats_skip_stale_preparation_without_delaying_first_or_mixed_opens() {
    let mut ctrl = PlaybackOrchestrator::new(
        FakeSession {
            kind: Some(Kind::Photo),
            local_path: Some("a.jpg".into()),
            ..Default::default()
        },
        Instant::now(),
    );
    let next = MediaUri::Local("next.heic".into());
    let video = MediaUri::Local("clip.mp4".into());
    assert!(!ctrl.should_coalesce_photo_uri(&next));
    let first = ctrl.begin_local_load(Some("b.jpg".into()));
    assert!(ctrl.should_coalesce_photo_uri(&next));
    assert!(!ctrl.should_coalesce_photo_uri(&video));
    let last = ctrl.begin_uri_load(Some(next.clone()), super::LocalOpenIntent::Select);
    assert!(ctrl.pending_uri_for(first).is_none());
    assert_eq!(ctrl.pending_uri_for(last), Some(&next));
    assert!(!ctrl.accept_prepared_load(first));
    assert_eq!(ctrl.pending_uri_for(last), Some(&next));
    let page = MediaUri::archive("book.cbz", "page.jpg");
    assert!(ctrl.should_coalesce_photo_uri(&page));
    let archive = ctrl.begin_uri_load(Some(page.clone()), super::LocalOpenIntent::Select);
    assert!(ctrl.pending_uri_for(last).is_none());
    assert!(ctrl.accept_prepared_local_load(last).is_none());
    assert_eq!(ctrl.pending_uri_for(archive), Some(&page));
    assert_eq!(
        ctrl.accept_prepared_local_load(archive),
        Some(super::LocalOpenIntent::Select)
    );
    assert!(ctrl.pending_uri_for(archive).is_none());
    ctrl.session_mut().loaded = false;
    assert!(ctrl.should_coalesce_photo_uri(&next));
    assert!(!ctrl.should_coalesce_photo_uri(&video));
    ctrl.session_mut().local_path = None;
    assert!(!ctrl.should_coalesce_photo_uri(&next));
    ctrl.session_mut().kind = Some(Kind::Video);
    ctrl.session_mut().local_path = Some(video.as_local_path().unwrap().to_owned());
    assert!(!ctrl.should_coalesce_photo_uri(&next));
    let cancelled = ctrl.begin_uri_load(Some(next.clone()), super::LocalOpenIntent::Select);
    assert!(ctrl.cancel_in_flight_load(false));
    assert!(ctrl.pending_uri_for(cancelled).is_none());
}

#[test]
fn photo_loading_indicator_survives_decode_and_cannot_leak_between_generations() {
    let now = Instant::now();
    let mut ctrl = PlaybackOrchestrator::new(
        FakeSession {
            kind: Some(Kind::Photo),
            local_path: Some("a.heic".into()),
            ..Default::default()
        },
        now,
    );
    let prepare = ctrl.begin_local_load(Some("a.heic".into()));
    assert!(ctrl.accept_prepared_load(prepare));
    ctrl.session_mut().loaded = false;
    let opening = ctrl.load_generation();
    assert!(!ctrl.maybe_show_loading_indicator(prepare));
    assert!(!ctrl.loading_visible());
    assert!(ctrl.maybe_show_loading_indicator(opening));
    let deliver = |ctrl: &mut PlaybackOrchestrator<FakeSession>, event, pending| {
        ctrl.process_session_updates(vec![event], pending, false, false, OnEof::Pause, now);
    };
    deliver(&mut ctrl, SessionEvent::Width(8064), false);
    assert!(ctrl.loading_visible());
    deliver(&mut ctrl, SessionEvent::Loaded, false);
    assert!(!ctrl.loading_visible());
    assert!(!ctrl.maybe_show_loading_indicator(opening));

    let next = ctrl.begin_local_load(Some("b.heic".into()));
    assert!(ctrl.maybe_show_loading_indicator(next));
    deliver(&mut ctrl, SessionEvent::Loaded, true);
    assert!(ctrl.loading_visible());
    assert!(ctrl.accept_prepared_load(next));
    ctrl.session_mut().loaded = false;
    assert!(!ctrl.maybe_show_loading_indicator(opening));
    assert!(ctrl.maybe_show_loading_indicator(ctrl.load_generation()));
    ctrl.session_mut().failed = true;
    deliver(&mut ctrl, SessionEvent::Error(-13), false);
    assert!(!ctrl.loading_visible());
    assert!(!ctrl.maybe_show_loading_indicator(ctrl.load_generation()));
}

#[test]
fn photo_slideshow_holds_through_decode_but_can_pass_a_failed_photo() {
    use super::{SlideshowContext, SlideshowState, SlideshowTick};

    let mut slides = SlideshowState::new();
    assert!(slides.toggle());
    let empty_revs = std::collections::BTreeMap::new();
    let mut tick = |session: &FakeSession| {
        let view = super::PlaybackView::new(session, UiLocale::En, false, &empty_revs);
        slides.on_tick(
            slides.generation(),
            SlideshowContext {
                media_kind: view.kind(),
                zoomed_or_panned: false,
                overlay_open: false,
                load_pending: view.photo_decode_pending(),
            },
            Instant::now(),
        )
    };
    let mut session = FakeSession {
        kind: Some(Kind::Photo),
        ..Default::default()
    };
    session.loaded = false;
    assert_eq!(tick(&session), SlideshowTick::Hold(Duration::from_secs(5)));
    session.loaded = true;
    assert_eq!(tick(&session), SlideshowTick::Advance);
    session.loaded = false;
    session.failed = true;
    assert_eq!(tick(&session), SlideshowTick::Advance);
}

#[test]
fn photo_stats_wait_for_the_new_local_image_and_discard_the_old_cache() {
    let now = Instant::now();
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), now);
    ctrl.refresh_cached_stats(true, now);
    assert_eq!(ctrl.cached_stats().unwrap().video_codec, "hevc");

    let session = ctrl.session_mut();
    session.kind = Some(Kind::Photo);
    session.local_path = Some("large.jpg".into());
    session.loaded = false;
    session.stats.video_codec = "mjpeg".into();
    ctrl.refresh_cached_stats(true, now);
    assert!(ctrl.cached_stats().is_none());
    ctrl.refresh_stats_if_due(now + STATS_REFRESH_INTERVAL);
    assert!(ctrl.cached_stats().is_none());
    assert_eq!(ctrl.session().full_refreshes.get(), 1);

    ctrl.session_mut().loaded = true;
    ctrl.refresh_cached_stats(true, now + STATS_REFRESH_INTERVAL);
    assert_eq!(ctrl.cached_stats().unwrap().video_codec, "mjpeg");
    assert_eq!(ctrl.session().full_refreshes.get(), 2);
}

#[test]
fn photo_and_video_transforms_follow_display_axes_and_only_announce_success() {
    for kind in [Kind::Photo, Kind::Video] {
        let session = FakeSession {
            kind: Some(kind),
            ..Default::default()
        };
        let mut ctrl = PlaybackOrchestrator::new(session, Instant::now());
        assert!(ctrl.can_rotate_or_flip());
        let rotation = ctrl.rotate_media(-90, "逆时针旋转 90°");
        assert_eq!(rotation.osd.as_deref(), Some("逆时针旋转 90°"));
        assert!(rotation.reset_image_view);
        assert_eq!(rotation.flip_pan_axis, None);
        assert_eq!(ctrl.view().display_rotation(), 270);
        let vertical = ctrl.flip_display_axis(false);
        assert_eq!(vertical.osd.as_deref(), Some("垂直镜像"));
        assert_eq!(vertical.flip_pan_axis, Some(1));
        assert!(!vertical.reset_image_view);
        assert!(ctrl.view().state().hflip);
        assert!(!ctrl.view().state().vflip);
        assert_eq!(ctrl.view().display_flips(), (false, true));
        assert_eq!(ctrl.session().commands, ["RotateMedia(-90)", "ToggleVFlip"]);

        for rotate in [true, false] {
            ctrl.session_mut().fail_next = Some(PlayerActionError::NotSeekable);
            let rejected = if rotate {
                ctrl.rotate_media(90, "Rotate")
            } else {
                ctrl.flip_display_axis(false)
            };
            assert!(rejected.error.is_some());
            assert!(rejected.osd.is_none());
            assert!(!rejected.reset_image_view);
            assert_eq!(rejected.flip_pan_axis, None);
            assert_eq!(ctrl.view().display_rotation(), 270);
            assert_eq!(ctrl.view().display_flips(), (false, true));
        }
    }
}

#[test]
fn explicit_track_speed_volume_and_screenshot_commands_resolve_osd_in_the_app_layer() {
    let t0 = Instant::now();
    let session = FakeSession {
        tracks: vec![
            test_track(TrackKind::Audio, 2, "Commentary", "eng", "aac", false),
            Track {
                external: true,
                ..test_track(TrackKind::Sub, 3, "CHS", "zh", "ass", true)
            },
        ],
        ..Default::default()
    };
    let mut ctrl = PlaybackOrchestrator::new(session, t0);

    // Track picks announce immediately (re-picking the active track still gets
    // feedback) and never latch the deferred cycle flags.
    let sub = ctrl.select_subtitle(3);
    assert_eq!(sub.osd.as_deref(), Some("字幕 · CHS · zh · ASS [外挂]"));
    let audio = ctrl.select_audio(2);
    assert_eq!(audio.osd.as_deref(), Some("音轨 · Commentary · eng · AAC"));
    assert!(!ctrl.deferred_osd.sub && !ctrl.deferred_osd.audio);
    // Unknown id (track list raced away): command still goes out, OSD stays quiet.
    assert!(ctrl.select_audio(9).osd.is_none());

    assert_eq!(ctrl.set_speed(1.5).osd.as_deref(), Some("倍速 · 1.50×"));
    assert_eq!(ctrl.session().state().speed, 1.5);

    // Slider volume reuses the deferred "音量 · N%" announcement.
    assert!(ctrl.set_volume(42.0, t0).osd.is_none());
    let r_vol = ctrl.session_events(
        vec![SessionEvent::Volume(42.0)],
        t0 + Duration::from_millis(100),
    );
    assert_eq!(r_vol.osd_messages, vec!["音量 · 42%"]);

    let shot_id = ctrl
        .screenshot(PathBuf::from("/tmp/Iris-x.png"), true, true)
        .unwrap();
    assert_ne!(shot_id, 0);
    assert_eq!(
        ctrl.session().commands,
        vec![
            "SelectSubtitle(Some(3))",
            "SelectAudio(Some(2))",
            "SelectAudio(Some(9))",
            "SetSpeed(1.50)",
            "SetVolume(42)",
            "Screenshot(Iris-x.png, true)",
        ]
    );

    // Failures surface as `error` and leave the volume announcement unset.
    ctrl.deferred_osd.volume = None;
    ctrl.session_mut().fail_next = Some(PlayerActionError::NotSeekable);
    assert!(ctrl.set_volume(10.0, t0).error.is_some());
    assert!(ctrl.deferred_osd.volume.is_none());
    ctrl.session_mut().fail_next = Some(PlayerActionError::NotSeekable);
    assert!(
        ctrl.screenshot(PathBuf::from("/tmp/x.png"), false, false)
            .is_err()
    );
    // A failed command drops its OSD instead of relying on the caller to
    // check `error` first.
    ctrl.session_mut().fail_next = Some(PlayerActionError::NotSeekable);
    let failed = ctrl.set_speed(2.0);
    assert!(failed.error.is_some() && failed.osd.is_none());

    // Slider drag: every mousemove re-sends SetVolume and refreshes the
    // announce window, but OSD only follows volume changes mpv reports, and
    // one report batch yields one message (the OSD slot is replaced, not
    // stacked).
    let t1 = t0 + Duration::from_secs(5);
    for (i, vol) in [43.0, 44.0, 44.0].into_iter().enumerate() {
        assert!(
            ctrl.set_volume(vol, t1 + Duration::from_millis(16 * i as u64))
                .osd
                .is_none()
        );
    }
    let r_drag = ctrl.session_events(
        vec![SessionEvent::Volume(43.0), SessionEvent::Volume(44.0)],
        t1 + Duration::from_millis(60),
    );
    assert_eq!(r_drag.osd_messages, vec!["音量 · 44%"]);
    // No OSD is shown when no session events are received.
    assert!(
        ctrl.set_volume(44.0, t1 + Duration::from_millis(80))
            .osd
            .is_none()
    );
    let r_same = ctrl.session_events(Vec::new(), t1 + Duration::from_millis(100));
    assert!(r_same.osd_messages.is_empty());
}

#[test]
fn video_eq_aspect_chapter_and_absolute_seek_commands_live_in_the_app_layer() {
    let t0 = Instant::now();
    let mut session = FakeSession::default();
    session.state.eq_contrast = 10;
    session.state.eq_gamma = -20;
    let mut ctrl = PlaybackOrchestrator::new(session, t0);

    // One channel changes, the other three carry over; values clamp to mpv's range.
    let bri = ctrl.set_video_eq(EqChannel::Brightness, 250);
    assert_eq!(bri.osd.as_deref(), Some("亮度 · +100"));
    let sat = ctrl.step_video_eq(EqChannel::Saturation, -5);
    assert_eq!(sat.osd.as_deref(), Some("饱和度 · -5"));
    assert_eq!(
        EqChannel::ALL.map(|ch| ch.value(ctrl.session().state())),
        [100, 10, -5, -20]
    );
    assert_eq!(
        ctrl.set_video_eq(EqChannel::Gamma, 0).osd.as_deref(),
        Some("伽马 · +0")
    );
    assert_eq!(ctrl.reset_video_eq().osd.as_deref(), Some("画面均衡已重置"));

    assert_eq!(
        ctrl.set_aspect(AspectMode::Ratio4x3).osd.as_deref(),
        Some("画面比例 · 4:3")
    );
    assert!(ctrl.select_chapter(2).osd.is_none());
    assert!(ctrl.seek_absolute(42.5).osd.is_none());
    assert_eq!(
        ctrl.session().commands,
        vec![
            "SetVideoEq(100,10,0,-20)",
            "SetVideoEq(100,10,-5,-20)",
            "SetVideoEq(100,10,-5,0)",
            "ResetVideoEq",
            "SetAspect(Ratio4x3)",
            "SelectChapter(2)",
            "SeekAbsolute(42.5)",
        ]
    );

    ctrl.session_mut().fail_next = Some(PlayerActionError::NotSeekable);
    assert!(ctrl.seek_absolute(1.0).error.is_some());
}

#[test]
fn video_eq_extreme_steps_clamp_and_preserve_other_channels() {
    for current in [-25, 25] {
        for (delta, expected) in [(i64::MAX, 100), (i64::MIN, -100)] {
            for channel in EqChannel::ALL {
                let mut session = FakeSession::default();
                session.state.eq_brightness = current;
                session.state.eq_contrast = current;
                session.state.eq_saturation = current;
                session.state.eq_gamma = current;
                let mut ctrl = PlaybackOrchestrator::new(session, Instant::now());

                let outcome = ctrl.step_video_eq(channel, delta);
                assert!(outcome.error.is_none());
                for other in EqChannel::ALL {
                    assert_eq!(
                        other.value(ctrl.session().state()),
                        if other == channel { expected } else { current }
                    );
                }
            }
        }
    }
}

#[test]
fn paused_video_clock_follows_late_position_and_overflow_resync() {
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), Instant::now());
    let seek = episode_tick(
        &mut ctrl,
        OnEof::Pause,
        vec![
            SessionEvent::Paused(true),
            SessionEvent::Position(4.2),
            SessionEvent::Seek,
        ],
    );
    assert!(seek.paused && seek.changes.seeked && seek.clock_changed);
    assert!(!seek.changes.seek_settled);
    let landed = episode_tick(&mut ctrl, OnEof::Pause, vec![SessionEvent::Position(4.8)]);
    assert!(landed.paused && !landed.changes.seeked && landed.clock_changed);
    assert!(landed.changes.seek_settled);
    assert_eq!(ctrl.view().state().time_pos, 4.8);
    let recovered = episode_tick(&mut ctrl, OnEof::Pause, vec![SessionEvent::QueueOverflow]);
    assert!(recovered.clock_changed);
}

#[test]
fn deferred_track_refresh_reports_recovered_timeline_changes_only_once() {
    let track = |id, selected| test_track(TrackKind::Audio, id, "", "", "aac", selected);
    let mut ctrl = PlaybackOrchestrator::new(
        FakeSession {
            tracks: vec![track(1, true), track(2, false)],
            ..Default::default()
        },
        Instant::now(),
    );
    assert!(ctrl.cycle_audio_track().error.is_none());
    ctrl.session_mut().deferred_tracks = Some(vec![track(1, false), track(2, true)]);
    let recovered = episode_tick(&mut ctrl, OnEof::Pause, vec![SessionEvent::QueueOverflow]);
    assert!(recovered.changes.audio_track_changed);
    assert!(!recovered.changes.duration_changed);
    assert_eq!(recovered.osd_messages.len(), 1);

    ctrl.session_mut().overflow_duration = Some(240.);
    let duration = episode_tick(&mut ctrl, OnEof::Pause, vec![SessionEvent::QueueOverflow]);
    assert!(!duration.changes.audio_track_changed);
    assert!(duration.changes.duration_changed);

    ctrl.session_mut().deferred_tracks = Some(vec![track(1, true), track(2, false)]);
    let refreshed = episode_tick(&mut ctrl, OnEof::Pause, vec![SessionEvent::TracksChanged]);
    assert!(refreshed.changes.audio_track_changed);
    assert!(!refreshed.changes.duration_changed);

    assert!(ctrl.cycle_audio_track().error.is_none());
    assert!(ctrl.select_audio(2).osd.is_some());
    let ack = episode_tick(
        &mut ctrl,
        OnEof::Pause,
        vec![SessionEvent::Audio("2".into())],
    );
    assert!(ack.osd_messages.is_empty());
}

#[test]
fn refresh_revokes_removed_subtitle_revisions_and_announces_only_confirmed_switches() {
    let mut ctrl = episode(0.);
    let subtitle = |id, selected| test_track(TrackKind::Sub, id, "Captions", "en", "ass", selected);
    ctrl.session_mut().tracks = vec![subtitle(1, true), subtitle(2, false)];
    assert!(ctrl.cycle_subtitle_track().error.is_none());
    let unchanged = episode_tick(&mut ctrl, OnEof::Pause, vec![SessionEvent::TracksChanged]);
    assert!(unchanged.osd_messages.is_empty() && unchanged.cycled_subtitle_track.is_none());
    let rev = ctrl.subtitle_track_revision(1);
    assert!(rev > 1 && ctrl.subtitle_track_revision(2) > 1);

    ctrl.session_mut().deferred_tracks = Some(vec![subtitle(3, true), subtitle(1, false)]);
    let recovered = episode_tick(&mut ctrl, OnEof::Pause, vec![SessionEvent::QueueOverflow]);
    assert!(recovered.changes.subtitle_track_changed);
    assert_eq!(recovered.osd_messages.len(), 1);
    assert!(recovered.cycled_subtitle_track.is_some());
    assert_eq!(ctrl.subtitle_track_revision(2), 1);
    assert!(ctrl.subtitle_track_revision(1) > rev && ctrl.subtitle_track_revision(3) > rev);

    assert!(ctrl.cycle_subtitle_track().error.is_none());
    assert!(ctrl.select_subtitle(1).osd.is_some());
    let picked = episode_tick(
        &mut ctrl,
        OnEof::Pause,
        vec![SessionEvent::SubtitleTrack("1".into())],
    );
    assert!(picked.osd_messages.is_empty() && picked.cycled_subtitle_track.is_none());
}

#[test]
fn overflow_reports_recovered_load_and_failure_once_and_clears_pending_pause() {
    let mut ctrl = PlaybackOrchestrator::new(
        FakeSession {
            loaded: false,
            overflow_load_result: Some(true),
            ..Default::default()
        },
        Instant::now(),
    );
    ctrl.playback_claim = PlaybackClaimState::UnpausePending;
    let overflow = |ctrl: &mut PlaybackOrchestrator<FakeSession>| {
        episode_tick(ctrl, OnEof::Pause, vec![SessionEvent::QueueOverflow])
    };

    let loaded = overflow(&mut ctrl);
    assert!(loaded.changes.loaded && loaded.changes.loaded_or_reconfigured);
    assert!(loaded.changes.other_session_changed && loaded.clock_changed);
    assert!(loaded.should_flush_subtitles);
    assert_eq!(ctrl.playback_claim_state(), PlaybackClaimState::Active);
    let unchanged = overflow(&mut ctrl);
    assert!(!unchanged.changes.loaded && !unchanged.should_flush_subtitles);
    assert!(unchanged.changes.other_session_changed && unchanged.clock_changed);

    ctrl.session_mut().overflow_load_result = Some(false);
    let failed = overflow(&mut ctrl);
    assert!(failed.changes.error_surfaced && failed.changes.other_session_changed);
    assert_eq!(failed.error_code, Some(-1));
    assert_eq!(overflow(&mut ctrl).error_code, None);
}

#[test]
fn overflow_recovers_eof_once_and_preserves_scrub_suppression() {
    for scrub in [false, true] {
        let mut ctrl = PlaybackOrchestrator::new(
            FakeSession {
                overflow_at_eof: true,
                ..Default::default()
            },
            Instant::now(),
        );
        if scrub {
            ctrl.seek_percent(100., true).unwrap();
        }
        let recovered = episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::QueueOverflow]);
        assert!(recovered.ended);
        assert_eq!(
            recovered.eof_outcome,
            if scrub {
                EofOutcome::SaveAndSettle
            } else {
                EofOutcome::SaveAndStepNext {
                    wrap: false,
                    shuffle: false,
                }
            }
        );
        let late = episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Ended(true)]);
        assert_eq!(late.eof_outcome, EofOutcome::None);
    }
}

#[test]
fn scrub_to_end_survives_queued_ticks_and_video_reconfiguration_until_eof() {
    for (updates, end) in [
        (vec![SessionEvent::Position(20.)], SessionEvent::Ended(true)),
        (
            vec![SessionEvent::Position(20.), SessionEvent::QueueOverflow],
            SessionEvent::Ended(true),
        ),
        (
            vec![SessionEvent::Reconfigured],
            SessionEvent::QueueOverflow,
        ),
    ] {
        let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), Instant::now());
        ctrl.seek_percent(100., true).unwrap();
        // Mirror the receipt recorded by the asynchronous mpv session.
        ctrl.session_mut()
            .state
            .track_submission(&Command::SeekPercent(100.), 7);
        episode_tick(&mut ctrl, OnEof::Next, updates);
        episode_tick(
            &mut ctrl,
            OnEof::Next,
            vec![
                SessionEvent::CommandReply { id: 7, error: 0 },
                SessionEvent::Seek,
                SessionEvent::Position(180.),
            ],
        );
        ctrl.session_mut().overflow_at_eof = true;
        let ended = episode_tick(&mut ctrl, OnEof::Next, vec![end]);
        assert_eq!(ended.eof_outcome, EofOutcome::SaveAndSettle);
    }

    let mut ctrl = episode(0.);
    ctrl.seek_percent(100., true).unwrap();
    ctrl.session_mut().fail_next = Some(PlayerActionError::NotSeekable);
    assert!(ctrl.replay_current().error.is_some());
    let end = episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Ended(true)]);
    assert_eq!(end.eof_outcome, EofOutcome::SaveAndSettle);
}

#[test]
fn only_the_last_seek_settles_once_even_in_the_same_second_while_playing() {
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), Instant::now());
    let pending = episode_tick(
        &mut ctrl,
        OnEof::Pause,
        vec![
            SessionEvent::Paused(false),
            SessionEvent::Seek,
            SessionEvent::Position(4.8),
            SessionEvent::Seek,
        ],
    );
    assert!(pending.changes.seeked && !pending.changes.seek_settled);
    let landed = episode_tick(&mut ctrl, OnEof::Pause, vec![SessionEvent::Position(4.2)]);
    assert!(!landed.paused && !landed.changes.seeked && landed.changes.seek_settled);
    assert_eq!(ctrl.view().state().time_pos, 4.2);
    let next = episode_tick(&mut ctrl, OnEof::Pause, vec![SessionEvent::Position(4.3)]);
    assert!(!next.changes.seek_settled);
}

#[test]
fn fixed_playback_event_sequence_produces_exact_domain_changes_osd_and_sleep_targets() {
    let t0 = Instant::now();
    let mut session = FakeSession {
        loaded: false,
        ..Default::default()
    };
    session.state.paused = true;
    session.tracks = vec![
        test_track(TrackKind::Audio, 1, "Main", "jpn", "aac", true),
        test_track(TrackKind::Audio, 2, "Commentary", "eng", "aac", false),
        Track {
            external: true,
            ..test_track(TrackKind::Sub, 1, "CHS", "zh", "ass", false)
        },
    ];
    let mut ctrl = PlaybackOrchestrator::new(session, t0);

    // Step 1: Load (`SessionEvent::Loaded` while paused -> sleep preventer stays false)
    let r_load = ctrl.session_events(vec![SessionEvent::Loaded], t0);
    assert_eq!(
        r_load.changes,
        PlaybackDomainChanges {
            media_kind: Some(Kind::Video),
            loaded_or_reconfigured: true,
            loaded: true,
            ..Default::default()
        }
    );
    assert!(r_load.should_flush_subtitles);
    assert!(!r_load.sleep_prevent_active);
    assert_eq!(
        r_load.now_playing_updated,
        Some(Some(NowPlayingSnapshot {
            title: "Sample Episode".into(),
            is_video: true,
        }))
    );

    // Step 2: Unpause (`SessionEvent::Paused(false)` -> sleep preventer activates!)
    let r_play = ctrl.session_events(
        vec![SessionEvent::Paused(false)],
        t0 + Duration::from_millis(100),
    );
    assert_eq!(
        r_play.changes,
        PlaybackDomainChanges {
            media_kind: Some(Kind::Video),
            pause_or_speed_changed: true,
            ..Default::default()
        }
    );
    assert!(r_play.sleep_prevent_active);
    assert!(r_play.now_playing_updated.is_some());

    // Step 3: Seek (`SessionEvent::Seek` + `Position(42.0)` within 2s -> NowPlaying throttled!)
    let r_seek = ctrl.session_events(
        vec![SessionEvent::Seek, SessionEvent::Position(42.0)],
        t0 + Duration::from_millis(300),
    );
    assert_eq!(
        r_seek.changes,
        PlaybackDomainChanges {
            media_kind: Some(Kind::Video),
            seeked: true,
            seek_settled: true,
            ..Default::default()
        }
    );
    assert!(r_seek.clock_changed);
    assert_eq!(r_seek.position, Some(42.0));
    assert!(r_seek.now_playing_updated.is_none());

    // Step 4: Speed (`SessionEvent::Speed(1.5)`)
    let r_speed = ctrl.session_events(
        vec![SessionEvent::Speed(1.5)],
        t0 + Duration::from_millis(400),
    );
    assert_eq!(
        r_speed.changes,
        PlaybackDomainChanges {
            media_kind: Some(Kind::Video),
            pause_or_speed_changed: true,
            ..Default::default()
        }
    );

    // Step 5: Subtitle switch + Audio switch + Volume announce (with 1s window check)
    let _ = ctrl.cycle_subtitle_track();
    let _ = ctrl.cycle_audio_track();
    ctrl.adjust_volume_by(5.0, t0 + Duration::from_millis(500))
        .unwrap();
    let r_tracks = ctrl.session_events(
        vec![
            SessionEvent::SubtitleTrack("1".into()),
            SessionEvent::Audio("2".into()),
            SessionEvent::Volume(85.0),
        ],
        t0 + Duration::from_millis(600),
    );
    assert!(r_tracks.changes.subtitle_track_changed);
    assert!(r_tracks.changes.audio_track_changed);
    assert!(r_tracks.changes.volume_changed);
    assert!(r_tracks.changes.affects_transport_popover());
    assert_eq!(
        r_tracks.osd_messages,
        vec![
            "音轨 · Commentary · eng · AAC",
            "字幕 · CHS · zh · ASS [外挂]",
            "音量 · 85%",
        ]
    );

    // Expired volume announcement (> 1s) must not emit stale OSD.
    ctrl.adjust_volume_by(-5.0, t0).unwrap();
    let r_late_vol = ctrl.session_events(
        vec![SessionEvent::Volume(80.0)],
        t0 + VOLUME_ANNOUNCE_WINDOW + Duration::from_millis(10),
    );
    assert!(r_late_vol.osd_messages.is_empty());

    // Step 6: EOF transition (`OnEof::Next` steps queue; `loop_file` settles without stepping)
    let r_eof_next = ctrl.process_session_updates(
        vec![SessionEvent::Ended(true)],
        false,
        false,
        false,
        OnEof::Next,
        t0 + Duration::from_secs(3),
    );
    assert_eq!(
        r_eof_next.eof_outcome,
        EofOutcome::SaveAndStepNext {
            wrap: false,
            shuffle: false,
        }
    );
    assert!(!r_eof_next.sleep_prevent_active);

    // Playback errors are suppressed when `scoped_released` or `media_load_pending` is true,
    // and surfaced otherwise.
    let suppressed = ctrl.process_session_updates(
        vec![SessionEvent::Error(-13)],
        false,
        true,
        false,
        OnEof::Pause,
        t0 + Duration::from_secs(4),
    );
    assert_eq!(suppressed.error_code, None);
    let surfaced = ctrl.session_events(vec![SessionEvent::Error(-13)], t0 + Duration::from_secs(4));
    assert_eq!(surfaced.error_code, Some(-13));
    assert!(surfaced.changes.error_surfaced);
}

#[test]
fn load_generation_fencing_pending_subtitles_and_gpu_reset_predicates_reject_stale_work() {
    let base = std::env::temp_dir().join("iris-r10-playback-unit");
    let first_mkv = base.join("first.mkv");
    let sub_a = base.join("A.srt");
    let sub_b = base.join("bad_sub.ass");
    let second_mp4 = base.join("second.mp4");

    let plan = plan_open_paths(vec![
        sub_a.clone(),
        first_mkv.clone(),
        sub_b.clone(),
        second_mp4.clone(),
    ]);
    assert_eq!(
        plan,
        OpenBatchPlan {
            package_to_review: None,
            ignored_paths: 0,
            media_action: OpenMediaBatchAction::MultiQueue(vec![
                first_mkv.clone(),
                second_mp4.clone(),
            ]),
            subtitles: vec![sub_a.clone(), sub_b.clone()],
        }
    );

    let mut pending = PendingSubtitles::default();
    let sub_a_primary = PendingSubtitle {
        path: sub_a.clone(),
        slot: SubtitleSlot::Primary,
    };
    let sub_b_primary = PendingSubtitle {
        path: sub_b.clone(),
        slot: SubtitleSlot::Primary,
    };
    let sub_a_secondary = PendingSubtitle {
        path: sub_a.clone(),
        slot: SubtitleSlot::Secondary,
    };
    pending.add(1, vec![sub_a_primary.clone()]);
    pending.add(2, vec![sub_a_primary.clone()]);
    pending.add(2, vec![sub_b_primary.clone()]);
    pending.add(2, vec![sub_a_secondary.clone()]);
    pending.advance(2, 3);
    assert_eq!(
        pending.take(3),
        vec![
            sub_a_primary.clone(),
            sub_b_primary.clone(),
            sub_a_secondary
        ]
    );
    pending.add(4, vec![sub_a_primary.clone()]);
    assert_eq!(pending.take(5), Vec::<PendingSubtitle>::new());

    let t0 = Instant::now();
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), t0);

    // Start Load #1 (`first.mkv`), attach subtitles, then supersede with Load #2 (`second.mp4`)!
    let gen1 = ctrl.begin_local_load(Some(first_mkv));
    assert!(!ctrl.enqueue_subtitles(vec![sub_a_primary.clone()], true));
    let gen2 = ctrl.begin_local_load(Some(second_mp4));
    assert_ne!(gen1, gen2);
    // Stale 150ms loading timer and stale preparation completion for `gen1` are discarded!
    assert!(!ctrl.maybe_show_loading_indicator(gen1));
    assert!(!ctrl.accept_prepared_load(gen1));
    assert!(ctrl.maybe_show_loading_indicator(gen2));
    assert!(ctrl.loading_visible());

    // Attach `[sub_a, sub_b]` to `gen2`; `accept_prepared_load(gen2)` advances them onto committed `gen3`!
    let _ = ctrl.enqueue_subtitles(vec![sub_a_primary, sub_b_primary], true);
    assert!(ctrl.accept_prepared_load(gen2));
    assert!(!ctrl.loading_visible());
    assert_eq!(ctrl.pending_path(), None);

    // Simulate partial subtitle failure on `bad_sub.ass`.
    ctrl.session_mut().fail_subtitle_name = Some("bad_sub".into());
    match ctrl.flush_pending_subtitles() {
        SubtitleFlushOutcome::PartialFailure { count, failed, .. } => {
            assert_eq!(count, 2);
            assert_eq!(failed, 1);
        }
        other => panic!("expected PartialFailure, got {other:?}"),
    }

    // Photo open arms `pending_photo_actual` only when `PhotoDefault::Actual`, and stats refresh honors 1s throttle.
    ctrl.session_mut().kind = Some(Kind::Photo);
    ctrl.on_media_open_succeeded(PhotoDefault::Actual);
    assert!(ctrl.take_pending_photo_actual());
    assert!(!ctrl.take_pending_photo_actual());
    ctrl.refresh_cached_stats(true, t0);
    assert!(!ctrl.refresh_stats_if_due(t0 + Duration::from_millis(400)));
    assert!(ctrl.refresh_stats_if_due(t0 + STATS_REFRESH_INTERVAL));
    assert_eq!(ctrl.cached_stats().and_then(|s| s.dropped_frames), Some(1));

    // GPU reset recovery predicate & method:
    let cur = ctrl.load_generation();
    assert!(!should_recover_after_gpu_reset(
        cur - 1,
        cur,
        Some(Kind::Video),
        true,
        false
    ));
    assert!(!should_recover_after_gpu_reset(
        cur,
        cur,
        Some(Kind::Video),
        true,
        true
    ));
    assert!(should_recover_after_gpu_reset(
        cur,
        cur,
        Some(Kind::Video),
        false,
        true
    ));
    assert!(should_recover_after_gpu_reset(
        cur,
        cur,
        Some(Kind::Photo),
        true,
        true
    ));
    assert!(!ctrl.recover_after_gpu_reset(cur - 1, false, &Settings::default(), 2.0, [1.0, -1.0]));
    assert!(ctrl.recover_after_gpu_reset(cur, true, &Settings::default(), 2.0, [1.0, -1.0]));
    assert_eq!(ctrl.session().recovered, vec![(2.0, [1.0, -1.0])]);
}

#[test]
fn late_audio_parameters_refresh_paused_info_without_another_query() {
    let now = Instant::now();
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), now);
    ctrl.refresh_cached_stats(true, now);
    let state = &mut ctrl.session_mut().state;
    state.paused = true;
    state.audio = "2".into();
    state.audio_parameters = iris_core::player::AudioParameters {
        codec: Some("pcm_s16le".into()),
        channels: Some("stereo".into()),
        sample_rate: Some(16000),
        ..Default::default()
    };
    let event = SessionEvent::AudioParameters {
        track: state.audio.clone(),
        parameters: Box::new(state.audio_parameters.clone()),
    };
    let late = SessionEvent::AudioParameters {
        track: "1".into(),
        parameters: Box::default(),
    };
    ctrl.session_events(vec![event, late], now);
    let stats = ctrl.cached_stats().unwrap();
    assert_eq!(stats.audio_codec, "pcm_s16le");
    assert_eq!(stats.audio_channels, "stereo");
    assert_eq!(stats.audio_sample_rate, Some(16000));
    ctrl.session_events(vec![SessionEvent::AudioBitrate(Some(512000))], now);
    assert_eq!(ctrl.cached_stats().unwrap().audio_bitrate, Some(512000.));
    assert_eq!(ctrl.session().full_refreshes.get(), 1);
}

#[test]
fn media_keys_sleep_preventer_and_media_info_badges_follow_session_state() {
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), Instant::now());
    assert_eq!(
        ctrl.media_info().as_deref(),
        Some("1920×1080 · 硬解 d3d11va")
    );
    ctrl.session_mut().state.video_codec = "h264".into();
    assert_eq!(
        ctrl.media_info().as_deref(),
        Some("1920×1080 · H.264 · 硬解 d3d11va")
    );
    ctrl.session_mut().state.video_codec = "hevc".into();
    assert_eq!(
        ctrl.media_info().as_deref(),
        Some("1920×1080 · HEVC · 硬解 d3d11va")
    );
    ctrl.session_mut().state.video_codec.clear();
    assert!(should_prevent_display_sleep(
        Some(Kind::Video),
        ctrl.session().is_loaded(),
        ctrl.session().state()
    ));
    assert!(matches!(
        ctrl.handle_media_key(MediaKeyInput::Play),
        MediaKeyOutcome::Ignored
    ));
    assert!(matches!(
        ctrl.handle_media_key(MediaKeyInput::Pause),
        MediaKeyOutcome::Executed {
            claimed_playback: false
        }
    ));
    assert!(!ctrl.should_prevent_sleep());
    assert!(matches!(
        ctrl.handle_media_key(MediaKeyInput::Pause),
        MediaKeyOutcome::Ignored
    ));
    assert!(matches!(
        ctrl.handle_media_key(MediaKeyInput::Play),
        MediaKeyOutcome::Executed {
            claimed_playback: true
        }
    ));
    assert!(matches!(
        ctrl.handle_media_key(MediaKeyInput::Next),
        MediaKeyOutcome::StepQueue { delta: 1 }
    ));

    ctrl.session_mut().kind = Some(Kind::Audio);
    assert!(!ctrl.should_prevent_sleep());
    assert_eq!(ctrl.media_info().as_deref(), Some("音频"));
}

#[test]
fn audio_device_list_is_cached_from_session_events() {
    let t0 = Instant::now();
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), t0);
    assert_eq!(ctrl.audio_devices().len(), 1);
    assert_eq!(ctrl.audio_devices()[0].name, "auto");

    let usb = AudioDevice {
        name: "coreaudio/usb".into(),
        description: "USB DAC".into(),
    };
    let report = ctrl.session_events(vec![SessionEvent::AudioDevices(vec![usb.clone()])], t0);
    assert!(report.changes.audio_devices_changed);
    assert!(report.changes.affects_transport_popover());
    assert!(!report.changes.other_session_changed);
    assert_eq!(ctrl.audio_devices(), [usb]);
}

#[test]
fn playlist_title_waits_for_the_same_load_commit_as_queue_selection() {
    let mut ctrl = PlaybackOrchestrator::new(
        FakeSession {
            title: Some("next".into()),
            local_path: Some("next.mp4".into()),
            loaded: false,
            ..Default::default()
        },
        Instant::now(),
    );
    assert_eq!(ctrl.view().current_title(), Some("next"));
    assert_eq!(ctrl.view().playlist_now_title(), None);
    ctrl.session_mut().loaded = true;
    assert_eq!(ctrl.view().playlist_now_title().as_deref(), Some("next"));
    ctrl.session_mut().loaded = false;
    ctrl.session_mut().title = None;
    assert_eq!(ctrl.view().playlist_now_title(), None);
}

#[test]
fn playback_view_reads_cached_state_and_finds_chapters() {
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), Instant::now());
    assert!(ctrl.view().chapter_index_at(10.0).is_none());

    ctrl.session_mut().state.chapters = [(0.0, "Intro"), (30.0, "Middle"), (60.0, "End")]
        .map(|(time, title)| Chapter {
            time,
            title: title.into(),
        })
        .into();
    ctrl.session_mut().state.speed = 1.5;

    let view = ctrl.view();
    assert_eq!(view.state().speed, 1.5);
    assert_eq!(view.chapter_index_at(10.0).map(|(ix, _)| ix), Some(0));
    // Within the 50 ms tolerance the next chapter already counts as current.
    assert_eq!(view.chapter_index_at(29.96).map(|(ix, _)| ix), Some(1));
    assert_eq!(
        view.chapter_index_at(90.0).map(|(_, c)| c.title.as_str()),
        Some("End")
    );
}

#[test]
fn window_shutdown_coordinator_enforces_video_surface_before_session_across_close_quit_and_drop() {
    let expected = vec![
        "1:sleep_preventer_off",
        "2:media_keys_released",
        "3:plugins_and_host_shutdown",
        "4:state_persisted",
        "5:video_surface_dropped",
        "6:session_shutdown",
    ];

    for triggers in [3usize, 2, 1] {
        let log: Rc<RefCell<Vec<&'static str>>> = Rc::default();
        let surface_alive = Rc::new(Cell::new(true));
        let mut coord = WindowShutdownCoordinator::default();
        let registration = coord.clone();
        assert!(!registration.is_done());
        let ctrl = PlaybackOrchestrator::new(FakeSession::default(), Instant::now());

        let mut invoke = || {
            coord.run_once(
                || {
                    assert!(
                        registration.is_done(),
                        "window must be excluded before teardown"
                    );
                    log.borrow_mut().push("1:sleep_preventer_off");
                },
                || log.borrow_mut().push("2:media_keys_released"),
                || log.borrow_mut().push("3:plugins_and_host_shutdown"),
                || log.borrow_mut().push("4:state_persisted"),
                || {
                    surface_alive.set(false);
                    log.borrow_mut().push("5:video_surface_dropped");
                },
                || {
                    assert!(
                        !surface_alive.get(),
                        "VideoSurface MUST be destroyed before Session::shutdown()"
                    );
                    ctrl.shutdown();
                    log.borrow_mut().push("6:session_shutdown");
                },
            )
        };

        assert!(invoke(), "first shutdown trigger must execute");
        for _ in 1..triggers {
            assert!(!invoke(), "subsequent shutdown triggers must be no-ops");
        }
        assert!(coord.is_done());
        assert_eq!(*log.borrow(), expected);
        assert_eq!(ctrl.session().shutdowns.get(), 1);
    }
}

#[test]
fn dual_subtitles_audio_delay_sub_pos_and_audio_fidelity_actions_work_end_to_end() {
    let t0 = Instant::now();
    let session = FakeSession {
        tracks: vec![
            test_track(TrackKind::Sub, 1, "CHS", "zh", "ass", true),
            Track {
                external: true,
                ..test_track(TrackKind::Sub, 2, "ENG", "en", "srt", false)
            },
        ],
        ..Default::default()
    };
    let mut ctrl = PlaybackOrchestrator::new(session, t0);

    let sec = ctrl.select_secondary_subtitle(Some(2));
    assert_eq!(sec.osd.as_deref(), Some("副字幕 · ENG · SRT [外挂]"));
    assert_eq!(ctrl.session().state().secondary_sub, "2");

    let toggle = ctrl.toggle_secondary_subtitles();
    assert_eq!(toggle.osd.as_deref(), Some("副字幕已隐藏"));
    let clear = ctrl.select_secondary_subtitle(None);
    assert_eq!(clear.osd.as_deref(), Some("副字幕已关闭"));
    assert!(ctrl.session().state().secondary_sub.is_empty());

    for _ in 0..3 {
        let _ = ctrl.adjust_audio_delay(0.05);
    }
    assert_eq!(ctrl.session().state().audio_delay, 0.15);
    assert_eq!(
        ctrl.adjust_audio_delay(-0.05).osd.as_deref(),
        Some("音画同步 · +0.10s")
    );
    assert_eq!(
        ctrl.adjust_audio_delay(20.0).osd.as_deref(),
        Some("音画同步 · +10.00s")
    );
    assert_eq!(
        ctrl.reset_audio_delay().osd.as_deref(),
        Some("音画同步 · 0.00s")
    );

    assert_eq!(
        ctrl.set_sub_pos(120).osd.as_deref(),
        Some("字幕位置 · 120%")
    );
    assert_eq!(ctrl.set_sub_pos(85).osd.as_deref(), Some("字幕位置 · 85%"));

    assert_eq!(
        ctrl.set_secondary_sub_pos(35, 0).osd.as_deref(),
        Some("副字幕位置 · 35%")
    );
    assert_eq!(ctrl.session().state().secondary_sub_pos, 35);
    assert_eq!(
        ctrl.set_secondary_sub_pos(-10, 0).osd.as_deref(),
        Some("副字幕位置 · 0%")
    );
    assert_eq!(ctrl.session().state().sub_pos, 85);

    let boost_on = ctrl.set_volume_boost(true);
    assert!(boost_on.error.is_none());
    assert_eq!(boost_on.osd.as_deref(), Some("音量增益 · 200%"));
    assert_eq!(ctrl.session().state().max_volume, BOOST_MAX_VOLUME);
    assert!(ctrl.set_audio_pitch_correction(false).error.is_none());
    assert_eq!(
        ctrl.session().commands,
        vec![
            "SelectSecondarySubtitle(Some(2))",
            "ToggleSecondarySubtitles",
            "SelectSecondarySubtitle(None)",
            "SetAudioDelay(0.05)",
            "SetAudioDelay(0.10)",
            "SetAudioDelay(0.15)",
            "SetAudioDelay(0.10)",
            "SetAudioDelay(10.00)",
            "SetAudioDelay(0.00)",
            "SetSubPos(120)",
            "SetSubPos(85)",
            "SetSecondarySubPos(35)",
            "SetSecondarySubPos(0)",
            "SetVolumeBoost(true)",
            "SetAudioPitchCorrection(false)",
        ]
    );
}

#[test]
fn secondary_sub_pos_clearance_pushes_effective_position_without_changing_the_announced_value() {
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), Instant::now());

    // User step: OSD announces the persisted value, mpv receives value + clearance.
    let stepped = ctrl.set_secondary_sub_pos(20, 4);
    assert!(stepped.error.is_none());
    assert_eq!(stepped.osd.as_deref(), Some("副字幕位置 · 20%"));
    assert_eq!(ctrl.session().state().secondary_sub_pos, 24);
    assert_eq!(ctrl.session().commands, ["SetSecondarySubPos(24)"]);

    // Clearance change: silent command, no OSD.
    let applied = ctrl.apply_secondary_sub_pos(20);
    assert!(applied.error.is_none());
    assert!(applied.osd.is_none());
    assert_eq!(ctrl.session().state().secondary_sub_pos, 20);
    assert_eq!(
        ctrl.session().commands,
        ["SetSecondarySubPos(24)", "SetSecondarySubPos(20)"]
    );

    // The effective position is clamped to MAX_SUB_POS; OSD still shows the setting.
    ctrl.set_secondary_sub_pos(1, i64::MAX);
    assert_eq!(ctrl.session().state.secondary_sub_pos, 150);
    let clamped = ctrl.set_secondary_sub_pos(148, 10);
    assert_eq!(clamped.osd.as_deref(), Some("副字幕位置 · 148%"));
    assert_eq!(ctrl.session().state().secondary_sub_pos, 150);

    // Negative clearance never pulls the subtitle upward.
    let negative = ctrl.set_secondary_sub_pos(30, -10);
    assert_eq!(negative.osd.as_deref(), Some("副字幕位置 · 30%"));
    assert_eq!(ctrl.session().state().secondary_sub_pos, 30);

    // Callers that compute the effective position themselves (stacked layout,
    // gap steps) push it with their own announcement.
    let announced = ctrl.push_secondary_sub_pos(42, Some("副字幕间距 · 10%".into()));
    assert!(announced.error.is_none());
    assert_eq!(announced.osd.as_deref(), Some("副字幕间距 · 10%"));
    assert_eq!(ctrl.session().state().secondary_sub_pos, 42);
}

#[test]
fn toggle_subtitles_hides_and_shows_both_slots_as_one_group() {
    let session = FakeSession {
        state: PlaybackState {
            subs_visible: true,
            secondary_sub: "2".into(),
            secondary_subs_visible: true,
            tracks: vec![test_track(
                TrackKind::Sub,
                1,
                "Primary",
                "zh",
                "subrip",
                true,
            )],
            ..Default::default()
        },
        ..Default::default()
    };
    let mut ctrl = PlaybackOrchestrator::new(session, Instant::now());

    let hide = ctrl.toggle_subtitles();
    assert_eq!(hide.osd.as_deref(), Some("字幕已隐藏"));
    assert!(!ctrl.session().state().subs_visible);
    assert!(!ctrl.session().state().secondary_subs_visible);

    let show = ctrl.toggle_subtitles();
    assert_eq!(show.osd.as_deref(), Some("字幕已显示"));
    assert!(ctrl.session().state().subs_visible);
    assert!(ctrl.session().state().secondary_subs_visible);

    let clear = ctrl.clear_primary_subtitle();
    assert_eq!(clear.osd.as_deref(), Some("主字幕已关闭"));
    assert!(ctrl.session().selected_track(TrackKind::Sub).is_none());
    assert!(ctrl.session().state().subs_visible);
    assert_eq!(ctrl.session().state().secondary_sub, "2");
}

#[test]
fn pro_video_eq_profiles_deinterlace_audio_processing_and_sub_style_dispatch_cleanly() {
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), Instant::now());

    // 1. One-click Video EQ profile updates all 4 channels and emits localized OSD.
    let cinema = ctrl.apply_video_eq_profile(VideoEqProfile::Cinema);
    assert!(cinema.error.is_none());
    assert_eq!(cinema.osd.as_deref(), Some("画面预设 · 影院"));
    assert_eq!(
        (
            ctrl.session().state().eq_brightness,
            ctrl.session().state().eq_contrast,
            ctrl.session().state().eq_saturation,
            ctrl.session().state().eq_gamma,
        ),
        VideoEqProfile::Cinema.eq_values()
    );
    assert_eq!(
        ctrl.apply_video_eq_profile(VideoEqProfile::Night)
            .osd
            .as_deref(),
        Some("画面预设 · 夜间")
    );

    // 2. Deinterlace, audio channels, and audio EQ preset commands & OSD.
    let deint = ctrl.set_deinterlace(DeinterlaceMode::Yes);
    assert_eq!(deint.osd.as_deref(), Some("去隔行 · 开启"));
    assert_eq!(ctrl.session().state().deinterlace, DeinterlaceMode::Yes);

    let ch = ctrl.set_audio_channels(AudioChannelsMode::Stereo);
    assert_eq!(ch.osd.as_deref(), Some("声道 · 立体声"));
    assert_eq!(
        ctrl.session().state().audio_channels,
        AudioChannelsMode::Stereo
    );

    let eq = ctrl.set_audio_eq_preset(AudioEqPreset::LateNight);
    assert_eq!(eq.osd.as_deref(), Some("音效 · 夜间"));
    assert_eq!(
        ctrl.session().state().audio_eq_preset,
        AudioEqPreset::LateNight
    );

    // 3. Subtitle styling dispatch from Settings.
    let settings = Settings {
        sub_font: "Noto Sans".into(),
        sub_border_size: 2.5,
        sub_shadow_offset: 1.5,
        sub_back_opacity: 40,
        sub_ass_override: AssOverride::Force,
        ..Default::default()
    };
    let sub = ctrl.apply_sub_style(&settings, Some("字幕样式已更新".into()));
    assert_eq!(sub.osd.as_deref(), Some("字幕样式已更新"));
    assert!(sub.error.is_none());

    // 4. Failed command suppresses OSD.
    ctrl.session_mut().fail_next = Some(PlayerActionError::NotSeekable);
    let failed = ctrl.set_audio_eq_preset(AudioEqPreset::Voice);
    assert!(failed.error.is_some() && failed.osd.is_none());

    assert_eq!(
        ctrl.session().commands,
        vec![
            "ApplyVideoEqProfile(Cinema)",
            "ApplyVideoEqProfile(Night)",
            "SetDeinterlace(Yes)",
            "SetAudioChannels(Stereo)",
            "SetAudioEqPreset(LateNight)",
            "SetSubStyle(Noto Sans,2.5,1.5,40,Force)",
        ]
    );
}

#[test]
fn ab_loop_uses_distinct_settled_endpoints_even_when_marked_backwards() {
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), Instant::now());
    ctrl.session_mut().state.ab_start = Some(20.);
    assert_eq!(
        ctrl.cycle_ab_loop().osd.as_deref(),
        Some("A-B 未改变 · 00:20")
    );
    ctrl.session_mut().state.time_pos = 5.;
    assert_eq!(
        ctrl.cycle_ab_loop().osd.as_deref(),
        Some("A-B 循环 · 00:05 – 00:20")
    );
    ctrl.session_mut().state.ab_end = Some(45.);
    for command in [
        Command::SeekAbsolute(42.),
        Command::FrameStep,
        Command::SubSeekNext,
    ] {
        ctrl.session_mut().state.track_submission(&command, 1);
        assert_eq!(ctrl.cycle_ab_loop().osd.as_deref(), Some("A-B 未改变"));
    }
    assert_eq!(ctrl.session().commands, ["SetAbLoop(5.000,20.000)"]);
}

#[test]
fn unmute_zero_volume_ab_osd_sub_delay_clamp_live_guards_and_is_failed_view() {
    let t0 = Instant::now();
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), t0);

    // 1. PlaybackView::is_failed reflects underlying session failure state.
    assert!(!ctrl.view().is_failed());
    ctrl.session_mut().failed = true;
    assert!(ctrl.view().is_failed());
    ctrl.session_mut().failed = false;

    // 2. Unmuting from volume <= 0.5 restores last_nonzero_volume (both muted and unmuted zero).
    assert!(ctrl.set_volume(72.0, t0).error.is_none());
    assert!(ctrl.set_volume(0.0, t0).error.is_none());
    assert_eq!(ctrl.session().state().volume, 0.0);
    let unmute = ctrl.toggle_mute();
    assert_eq!(unmute.osd.as_deref(), Some("已取消静音"));
    assert_eq!(ctrl.session().state().volume, 72.0);
    assert!(!ctrl.session().state().muted);

    // Mute at 72%, drag to 0% while muted, then unmute restores 72%.
    let muted = ctrl.toggle_mute();
    assert_eq!(muted.osd.as_deref(), Some("已静音"));
    assert!(ctrl.session().state().muted);
    ctrl.session_mut().state.volume = 0.0;
    let restored = ctrl.toggle_mute();
    assert_eq!(restored.osd.as_deref(), Some("已取消静音"));
    assert_eq!(ctrl.session().state().volume, 72.0);
    assert!(!ctrl.session().state().muted);

    // 3. A-B loop OSD feedback across Set A, Set B, endpoint adjustment, and Clear.
    ctrl.session_mut().state.time_pos = 15.0;
    assert_eq!(
        ctrl.cycle_ab_loop().osd.as_deref(),
        Some("A-B 起点 · 00:15")
    );
    ctrl.session_mut().state.ab_start = Some(15.0);
    ctrl.session_mut().state.time_pos = 45.0;
    assert_eq!(
        ctrl.cycle_ab_loop().osd.as_deref(),
        Some("A-B 循环 · 00:15 – 00:45")
    );
    ctrl.session_mut().state.ab_end = Some(45.0);
    ctrl.session_mut().state.time_pos = 42.0;
    assert_eq!(
        ctrl.cycle_ab_loop().osd.as_deref(),
        Some("A-B 已调整 · 00:15 – 00:42")
    );
    assert!(
        ctrl.session()
            .commands
            .contains(&"SetAbLoop(15.000,42.000)".to_owned())
    );
    ctrl.set_locale(UiLocale::En);
    assert_eq!(
        ctrl.clear_ab_loop().osd.as_deref(),
        Some("A-B Loop Cleared")
    );

    // 4. Subtitle delay OSD clamps strictly to [-60.0, 60.0].
    ctrl.session_mut().state.sub_delay = 59.8;
    let clamped = ctrl.adjust_sub_delay(1.0);
    assert_eq!(clamped.osd.as_deref(), Some("Sub Delay · +60.0s"));
    assert_eq!(ctrl.session().state().sub_delay, 60.0);

    // 5. Live and unloaded streams guard seek_relative_step and toggle_loop with zero OSD/commands.
    ctrl.session_mut().commands.clear();
    ctrl.session_mut().state.is_live = true;
    assert!(ctrl.seek_relative_step(5.0, true).osd.is_none());
    assert!(ctrl.toggle_loop().osd.is_none());
    ctrl.session_mut().state.is_live = false;
    ctrl.session_mut().loaded = false;
    assert!(ctrl.seek_relative_step(5.0, true).osd.is_none());
    assert!(ctrl.toggle_loop().osd.is_none());
    assert!(ctrl.session().commands.is_empty());
}

#[test]
fn speed_shortcut_taps_step_by_0_01_and_holding_accelerates_smoothly() {
    let t0 = Instant::now();
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), t0);

    // 1. Repeated single taps with key-up reset always advance by exact 0.01x.
    let tap1 = ctrl.step_speed_shortcut(1, SpeedStep::Cents1, t0);
    assert_eq!(tap1.osd.as_deref(), Some("倍速 · 1.01×"));
    assert_eq!(ctrl.session().state().speed, 1.01);
    ctrl.reset_speed_shortcut_ramp();

    let tap2 = ctrl.step_speed_shortcut(1, SpeedStep::Cents1, t0 + Duration::from_millis(80));
    assert_eq!(tap2.osd.as_deref(), Some("倍速 · 1.02×"));
    assert_eq!(ctrl.session().state().speed, 1.02);
    ctrl.reset_speed_shortcut_ramp();

    let down_tap = ctrl.step_speed_shortcut(-1, SpeedStep::Cents1, t0 + Duration::from_millis(160));
    assert_eq!(down_tap.osd.as_deref(), Some("倍速 · 1.01×"));
    assert_eq!(ctrl.session().state().speed, 1.01);
    ctrl.reset_speed_shortcut_ramp();

    // Non-keyboard fine step also moves by exact 0.01x without arming a hold ramp.
    let fine = ctrl.step_speed_fine(-1, SpeedStep::Cents1);
    assert_eq!(fine.osd.as_deref(), Some("倍速 · 1.00×"));
    assert_eq!(ctrl.session().state().speed, 1.0);

    // 2. Holding SpeedUp (450ms OS repeat delay, then 30ms ticks) accelerates
    // smoothly across all three phases to 4.00x even if a stale mpv Speed event lags.
    let hold_start = t0 + Duration::from_secs(2);
    assert_eq!(
        ctrl.step_speed_shortcut(1, SpeedStep::Cents1, hold_start)
            .osd
            .as_deref(),
        Some("倍速 · 1.01×")
    );
    let repeat0 = hold_start + Duration::from_millis(450);
    assert_eq!(
        ctrl.step_speed_shortcut(1, SpeedStep::Cents1, repeat0)
            .osd
            .as_deref(),
        Some("倍速 · 1.03×")
    );

    // Simulate a lagged mpv Speed(1.01) echo mid-hold; the ramp must not regress backwards.
    ctrl.session_mut().state.speed = 1.01;
    let tick1 = ctrl.step_speed_shortcut(1, SpeedStep::Cents1, repeat0 + Duration::from_millis(30));
    assert_eq!(tick1.osd.as_deref(), Some("倍速 · 1.05×"));
    assert_eq!(ctrl.session().state().speed, 1.05);

    let mut now = repeat0 + Duration::from_millis(30);
    let mut prev = ctrl.session().state().speed;
    let mut max_step = 0.0_f64;
    for _ in 0..60 {
        now += Duration::from_millis(30);
        let _ = ctrl.step_speed_shortcut(1, SpeedStep::Cents1, now);
        let cur = ctrl.session().state().speed;
        assert!(cur >= prev, "held speed must be monotonic");
        max_step = max_step.max(cur - prev);
        prev = cur;
    }
    assert_eq!(ctrl.session().state().speed, 4.0);
    assert!(
        max_step >= 0.08,
        "held shortcut should accelerate past phase 1/2 (max per-30ms step was {max_step:.3})"
    );

    // 3. Reversing direction without a key-up resets back to an exact -0.01x tap.
    let rev_t = now + Duration::from_millis(30);
    let rev = ctrl.step_speed_shortcut(-1, SpeedStep::Cents1, rev_t);
    assert_eq!(rev.osd.as_deref(), Some("倍速 · 3.99×"));
    assert_eq!(ctrl.session().state().speed, 3.99);

    // 4. A stale gap (>1200ms after initial press) resets to a fresh 0.01x tap.
    let stale_t = rev_t + Duration::from_millis(1300);
    let stale = ctrl.step_speed_shortcut(-1, SpeedStep::Cents1, stale_t);
    assert_eq!(stale.osd.as_deref(), Some("倍速 · 3.98×"));
    assert_eq!(ctrl.session().state().speed, 3.98);

    // 5. Holding SpeedDown clamps cleanly at 0.25x.
    let mut down_t = stale_t + Duration::from_millis(450);
    let _ = ctrl.step_speed_shortcut(-1, SpeedStep::Cents1, down_t);
    for _ in 0..80 {
        down_t += Duration::from_millis(30);
        let _ = ctrl.step_speed_shortcut(-1, SpeedStep::Cents1, down_t);
    }
    assert_eq!(ctrl.session().state().speed, 0.25);
}

#[test]
fn speed_shortcut_honors_coarse_steps_and_holds_exact_multiples() {
    let t0 = Instant::now();
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), t0);

    // 0.05x single taps.
    let up = ctrl.step_speed_shortcut(1, SpeedStep::Cents5, t0);
    assert_eq!(up.osd.as_deref(), Some("倍速 · 1.05×"));
    assert_eq!(ctrl.session().state().speed, 1.05);
    ctrl.reset_speed_shortcut_ramp();

    let fine_down = ctrl.step_speed_fine(-1, SpeedStep::Cents5);
    assert_eq!(fine_down.osd.as_deref(), Some("倍速 · 1.00×"));
    assert_eq!(ctrl.session().state().speed, 1.0);

    // 0.10x taps and held repeats stay exact 0.10x multiples even when mpv lags behind.
    let h0 = t0 + Duration::from_secs(1);
    assert_eq!(
        ctrl.step_speed_shortcut(1, SpeedStep::Cents10, h0)
            .osd
            .as_deref(),
        Some("倍速 · 1.10×")
    );
    let r0 = h0 + Duration::from_millis(450);
    assert_eq!(
        ctrl.step_speed_shortcut(1, SpeedStep::Cents10, r0)
            .osd
            .as_deref(),
        Some("倍速 · 1.20×")
    );
    // Simulate a lagged mpv Speed(1.10) echo mid-hold; paced 30ms repeats must not overshoot
    // or regress, and advance to an exact 1.30x multiple once 100ms of hold time accumulates.
    ctrl.session_mut().state.speed = 1.10;
    let mut r_tick = r0;
    let mut reached_130 = None;
    for _ in 0..4 {
        r_tick += Duration::from_millis(30);
        let out = ctrl.step_speed_shortcut(1, SpeedStep::Cents10, r_tick);
        if out.osd.is_some() {
            reached_130 = out.osd;
        }
    }
    assert_eq!(reached_130.as_deref(), Some("倍速 · 1.30×"));
    assert_eq!(ctrl.session().state().speed, 1.30);
    ctrl.reset_speed_shortcut_ramp();

    // 0.25x steps advance cleanly by 0.25x and clamp at bounds.
    let _ = ctrl.reset_speed();
    assert_eq!(
        ctrl.step_speed_shortcut(1, SpeedStep::Cents25, r_tick + Duration::from_millis(100))
            .osd
            .as_deref(),
        Some("倍速 · 1.25×")
    );
    ctrl.reset_speed_shortcut_ramp();
    assert_eq!(
        ctrl.step_speed_shortcut(1, SpeedStep::Cents25, r_tick + Duration::from_millis(200))
            .osd
            .as_deref(),
        Some("倍速 · 1.50×")
    );
}

#[test]
fn media_open_clears_stale_track_announcements_and_speed_ramp() {
    let t0 = Instant::now();
    let session = FakeSession {
        kind: Some(Kind::Video),
        loaded: true,
        state: PlaybackState {
            speed: 1.0,
            ..Default::default()
        },
        tracks: vec![
            test_track(TrackKind::Audio, 1, "Main", "en", "aac", true),
            test_track(TrackKind::Audio, 2, "Alt", "ja", "aac", false),
            test_track(TrackKind::Sub, 1, "Sub", "en", "srt", true),
        ],
        ..Default::default()
    };
    let mut ctrl = PlaybackOrchestrator::new(session, t0);

    // Arm track cycle OSD flags and an active held speed ramp on file A.
    let _ = ctrl.cycle_audio_track();
    let _ = ctrl.cycle_subtitle_track();
    let _ = ctrl.step_speed_shortcut(1, SpeedStep::Cents1, t0);
    let _ = ctrl.step_speed_shortcut(1, SpeedStep::Cents1, t0 + Duration::from_millis(450));
    assert!(ctrl.deferred_osd.audio && ctrl.deferred_osd.sub && ctrl.speed_ramp.is_some());

    // Switching to file B clears all transient per-file OSD/ramp flags.
    ctrl.on_media_open_succeeded(PhotoDefault::Fit);
    assert!(!ctrl.deferred_osd.audio && !ctrl.deferred_osd.sub && ctrl.speed_ramp.is_none());

    // Initial mpv track events on file B must NOT flash stale OSDs.
    let report = ctrl.session_events(
        vec![
            SessionEvent::Audio("1".into()),
            SessionEvent::SubtitleTrack("1".into()),
        ],
        t0 + Duration::from_millis(500),
    );
    assert!(report.osd_messages.is_empty());

    // Failed media open also clears stale flags.
    let _ = ctrl.cycle_audio_track();
    let _ = ctrl.cycle_subtitle_track();
    let _ = ctrl.step_speed_shortcut(1, SpeedStep::Cents1, t0 + Duration::from_millis(600));
    let _ = ctrl.on_media_open_failed(t0 + Duration::from_millis(650));
    assert!(!ctrl.deferred_osd.audio && !ctrl.deferred_osd.sub && ctrl.speed_ramp.is_none());
}

// Delivery boundaries are arbitrary. Compare the observable decisions for every
// partition of one trace, with a duplicate terminal notification after it.
#[track_caller]
fn expect_eof_across_batches<const N: usize>(
    trace: impl Fn() -> (PlaybackOrchestrator<FakeSession>, [SessionEvent; N]),
    expected: EofOutcome,
) {
    for cuts in 0..(1 << (N - 1)) {
        let (mut ctrl, events) = trace();
        let commands = ctrl.session().commands.len();
        let mut decisions = Vec::new();
        let mut batch = Vec::new();
        for (index, event) in events.into_iter().enumerate() {
            batch.push(event);
            if index + 1 == N || cuts & (1 << index) != 0 {
                let report = episode_tick(&mut ctrl, OnEof::Next, std::mem::take(&mut batch));
                if report.eof_outcome != EofOutcome::None {
                    decisions.push(report.eof_outcome);
                }
            }
        }
        assert_eq!(decisions, [expected], "batch cuts {cuts:b}");
        let late = episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Ended(true)]);
        assert_eq!(late.eof_outcome, EofOutcome::None);
        assert_eq!(ctrl.session().commands.len(), commands);
    }
}

#[test]
fn eof_batches_keep_open_pause_does_not_cancel_continuous_playback() {
    use SessionEvent::*;
    let next = EofOutcome::SaveAndStepNext {
        wrap: false,
        shuffle: false,
    };
    for kind in [Kind::Video, Kind::Audio] {
        for order in 0..6 {
            expect_eof_across_batches(
                || {
                    let mut ctrl = PlaybackOrchestrator::new(
                        FakeSession {
                            kind: Some(kind),
                            async_pause: true,
                            ..Default::default()
                        },
                        Instant::now(),
                    );
                    ctrl.session_mut().state.paused = true;
                    assert!(ctrl.toggle_pause().claimed_playback);
                    ctrl.session_mut()
                        .state
                        .track_submission(&Command::TogglePlayback, 1);
                    let mut resume = [CommandReply { id: 1, error: 0 }, Paused(false)];
                    if order >= 3 {
                        resume.swap(0, 1);
                    }
                    let [first, second] = resume;
                    let mut tail = [Position(179.75), Paused(true), Ended(true)];
                    match order % 3 {
                        1 => tail.swap(1, 2),
                        2 => tail.swap(0, 1),
                        _ => {}
                    }
                    let [a, b, c] = tail;
                    (ctrl, [first, second, Position(41.), a, b, c])
                },
                next,
            );
        }
    }
    expect_eof_across_batches(
        || {
            let ctrl = PlaybackOrchestrator::new(
                FakeSession {
                    overflow_at_eof: true,
                    ..Default::default()
                },
                Instant::now(),
            );
            (ctrl, [Position(30.), Paused(true), QueueOverflow])
        },
        next,
    );
}

#[test]
fn eof_batches_respect_pause_ownership_and_paused_seek() {
    use SessionEvent::*;
    for sibling in [false, true] {
        for order in 0..6 {
            expect_eof_across_batches(
                || {
                    let mut ctrl = PlaybackOrchestrator::new(
                        FakeSession {
                            async_pause: true,
                            ..Default::default()
                        },
                        Instant::now(),
                    );
                    if sibling {
                        assert!(ctrl.yield_playback(false));
                    } else {
                        assert!(matches!(
                            ctrl.handle_media_key(MediaKeyInput::Pause),
                            MediaKeyOutcome::Executed { .. }
                        ));
                    }
                    ctrl.session_mut()
                        .state
                        .track_submission(&Command::SetPaused(true), 8);
                    let mut events = [CommandReply { id: 8, error: 0 }, Paused(true), Ended(true)];
                    if order >= 3 {
                        events.swap(0, 1);
                    }
                    events.rotate_left(order % 3);
                    (ctrl, events)
                },
                EofOutcome::SaveAndSettle,
            );
        }
    }
    expect_eof_across_batches(
        || {
            let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), Instant::now());
            ctrl.session_mut().state.paused = true;
            assert!(ctrl.seek_absolute(180.).repositioned);
            (ctrl, [Seek, Position(180.), Ended(true)])
        },
        EofOutcome::SaveAndSettle,
    );
}

#[test]
fn eof_batches_intervening_control_or_replacement_owns_a_paused_item() {
    use SessionEvent::*;
    for action in ["seek", "pause", "sibling", "replacement", "pending play"] {
        let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), Instant::now());
        episode_tick(&mut ctrl, OnEof::Next, vec![Position(32.), Paused(true)]);
        match action {
            "seek" => assert!(ctrl.seek_absolute(180.).repositioned),
            "pause" => assert!(matches!(
                ctrl.handle_media_key(MediaKeyInput::Pause),
                MediaKeyOutcome::Ignored
            )),
            "sibling" => assert!(!ctrl.yield_playback(false)),
            "replacement" => {
                ctrl.begin_local_load(Some(PathBuf::from("another.mp4")));
                ctrl.on_media_open_succeeded(PhotoDefault::Fit);
                episode_tick(&mut ctrl, OnEof::Next, vec![Loaded, Paused(true)]);
            }
            "pending play" => {
                ctrl.session_mut().async_pause = true;
                assert!(ctrl.toggle_pause().claimed_playback);
                ctrl.session_mut()
                    .state
                    .track_submission(&Command::TogglePlayback, 4);
                episode_tick(
                    &mut ctrl,
                    OnEof::Next,
                    vec![CommandReply { id: 3, error: 0 }, Paused(false)],
                );
            }
            _ => unreachable!(),
        }
        let report = episode_tick(&mut ctrl, OnEof::Next, vec![Ended(true)]);
        assert_eq!(report.eof_outcome, EofOutcome::SaveAndSettle, "{action}");
    }
}

#[test]
fn eof_batches_late_play_receipt_cannot_authorize_an_earlier_end() {
    use SessionEvent::*;
    expect_eof_across_batches(
        || {
            let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), Instant::now());
            ctrl.session_mut().async_pause = true;
            ctrl.session_mut().state.paused = true;
            assert!(ctrl.toggle_pause().claimed_playback);
            ctrl.session_mut()
                .state
                .track_submission(&Command::TogglePlayback, 9);
            (
                ctrl,
                [
                    Paused(false),
                    Ended(true),
                    CommandReply { id: 9, error: 0 },
                    Paused(true),
                ],
            )
        },
        EofOutcome::SaveAndSettle,
    );
}

#[test]
fn eof_batches_stale_unpause_cannot_cancel_an_explicit_pause_in_flight() {
    use SessionEvent::*;
    for first in [true, false] {
        expect_eof_across_batches(
            || {
                let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), Instant::now());
                ctrl.session_mut().async_pause = true;
                assert!(!ctrl.toggle_pause().claimed_playback);
                ctrl.session_mut()
                    .state
                    .track_submission(&Command::TogglePlayback, 7);
                let mut updates = [
                    Paused(true),
                    Paused(false),
                    CommandReply { id: 7, error: 0 },
                    Paused(true),
                    Ended(true),
                ];
                if first {
                    updates.swap(0, 2);
                }
                (ctrl, updates)
            },
            EofOutcome::SaveAndSettle,
        );
    }
}

#[test]
fn eof_batches_automatic_outro_seek_preserves_the_playing_intent() {
    use SessionEvent::*;
    expect_eof_across_batches(
        || {
            let mut ctrl = episode(0.);
            for pos in [164.9, 165.1] {
                episode_tick(&mut ctrl, OnEof::Next, vec![Position(pos)]);
            }
            assert_eq!(ctrl.session().commands, ["SeekAbsolute(180)"]);
            (ctrl, [Seek, Position(180.), Paused(true), Ended(true)])
        },
        EofOutcome::SaveAndStepNext {
            wrap: false,
            shuffle: false,
        },
    );
}

#[test]
fn eof_outcome_covers_all_five_modes_scrub_seek_live_duration_guards_and_replay_current() {
    let t0 = Instant::now();
    let fire = |setup: &dyn Fn(&mut FakeSession),
                events: Vec<SessionEvent>,
                scrub_seeking: bool,
                on_eof: OnEof| {
        let mut session = FakeSession::default();
        setup(&mut session);
        let mut ctrl = PlaybackOrchestrator::new(session, t0);
        ctrl.process_session_updates(events, false, false, scrub_seeking, on_eof, t0)
    };

    // All 5 OnEof modes on normal video playback.
    let normal_eof = |mode| fire(&|_| {}, vec![SessionEvent::Ended(true)], false, mode).eof_outcome;
    assert_eq!(normal_eof(OnEof::Pause), EofOutcome::SaveAndSettle);
    assert_eq!(
        normal_eof(OnEof::Next),
        EofOutcome::SaveAndStepNext {
            wrap: false,
            shuffle: false,
        }
    );
    assert_eq!(
        normal_eof(OnEof::RepeatAll),
        EofOutcome::SaveAndStepNext {
            wrap: true,
            shuffle: false,
        }
    );
    assert_eq!(normal_eof(OnEof::Loop), EofOutcome::SaveAndSettle);
    assert_eq!(
        normal_eof(OnEof::Shuffle),
        EofOutcome::SaveAndStepNext {
            wrap: true,
            shuffle: true,
        }
    );

    // Guard 1: scrubbing past end settles instead of auto-stepping to the next track.
    assert_eq!(
        fire(
            &|_| {},
            vec![SessionEvent::Ended(true)],
            true,
            OnEof::RepeatAll
        )
        .eof_outcome,
        EofOutcome::SaveAndSettle
    );

    // Guard 2: seeking while already paused settles instead of auto-stepping.
    assert_eq!(
        fire(
            &|s| s.state.paused = true,
            vec![SessionEvent::Seek, SessionEvent::Ended(true)],
            false,
            OnEof::Next
        )
        .eof_outcome,
        EofOutcome::SaveAndSettle
    );
    // Seeking while actively playing still auto-steps when playback naturally reaches EOF.
    assert_eq!(
        fire(
            &|s| s.state.paused = false,
            vec![SessionEvent::Seek, SessionEvent::Ended(true)],
            false,
            OnEof::Next
        )
        .eof_outcome,
        EofOutcome::SaveAndStepNext {
            wrap: false,
            shuffle: false,
        }
    );

    // Guard 3: zero/non-finite duration, live streams, photos, and loop_file never auto-step.
    for setup in [
        &(|s: &mut FakeSession| s.state.duration = 0.0) as &dyn Fn(&mut FakeSession),
        &|s: &mut FakeSession| s.state.duration = f64::NAN,
        &|s: &mut FakeSession| s.state.is_live = true,
        &|s: &mut FakeSession| s.kind = Some(Kind::Photo),
        &|s: &mut FakeSession| s.state.loop_file = true,
    ] {
        assert_eq!(
            fire(
                setup,
                vec![SessionEvent::Ended(true)],
                false,
                OnEof::Shuffle
            )
            .eof_outcome,
            EofOutcome::SaveAndSettle
        );
    }

    // Guard 4: errors take precedence even when an EOF was already queued.
    for events in [
        vec![SessionEvent::Error(-13)],
        vec![SessionEvent::Ended(true), SessionEvent::Error(-13)],
    ] {
        let report = fire(&|_| {}, events, false, OnEof::Next);
        assert_eq!(report.eof_outcome, EofOutcome::None);
        assert_eq!(report.error_code, Some(-13));
    }

    // `replay_current` uses `SetPaused(false)` at EOF and `SeekAbsolute(0.0)` mid-playback,
    // and is a safe no-op for live streams, photos, and unloaded sessions.
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), t0);
    ctrl.session_mut().state.ended = true;
    assert!(ctrl.replay_current().error.is_none());
    ctrl.session_mut().state.ended = false;
    assert!(ctrl.replay_current().error.is_none());
    assert_eq!(
        ctrl.session().commands,
        vec!["SetPaused(false)", "SeekAbsolute(0)"]
    );

    for setup in [
        &(|s: &mut FakeSession| s.state.is_live = true) as &dyn Fn(&mut FakeSession),
        &|s: &mut FakeSession| s.kind = Some(Kind::Photo),
        &|s: &mut FakeSession| s.loaded = false,
    ] {
        let mut s = FakeSession::default();
        setup(&mut s);
        let mut guard_ctrl = PlaybackOrchestrator::new(s, t0);
        let _ = guard_ctrl.replay_current();
        assert!(guard_ctrl.session().commands.is_empty());
    }

    // Drag-release / timeline click near 100% (`seek_percent` -> `scrub_seeking = false` -> `Ended(true)`)
    // settles without auto-stepping, while a mid-track seek settles position and later natural EOF still steps.
    let mut scrub_ctrl = PlaybackOrchestrator::new(FakeSession::default(), t0);
    scrub_ctrl.seek_percent(100.0, true).unwrap();
    let r_drag_release = scrub_ctrl.process_session_updates(
        vec![SessionEvent::Ended(true)],
        false,
        false,
        false,
        OnEof::RepeatAll,
        t0,
    );
    assert_eq!(r_drag_release.eof_outcome, EofOutcome::SaveAndSettle);

    scrub_ctrl.session_mut().state.ended = false;
    scrub_ctrl.seek_percent(50.0, true).unwrap();
    scrub_ctrl
        .session_mut()
        .state
        .track_submission(&Command::SeekPercent(50.), 8);
    let _ = scrub_ctrl.process_session_updates(
        vec![
            SessionEvent::CommandReply { id: 8, error: 0 },
            SessionEvent::Seek,
            SessionEvent::Position(90.0),
        ],
        false,
        false,
        false,
        OnEof::RepeatAll,
        t0,
    );
    let r_natural = scrub_ctrl.process_session_updates(
        vec![SessionEvent::Ended(true)],
        false,
        false,
        false,
        OnEof::RepeatAll,
        t0,
    );
    assert_eq!(
        r_natural.eof_outcome,
        EofOutcome::SaveAndStepNext {
            wrap: true,
            shuffle: false,
        }
    );

    // Cross-batch paused seek (`Seek` in batch 1, `Ended(true)` in batch 2) and forward `frame_step`
    // at the final frame both settle without auto-stepping.
    let mut paused_ctrl = PlaybackOrchestrator::new(FakeSession::default(), t0);
    paused_ctrl.session_mut().state.paused = true;
    let _ = paused_ctrl.process_session_updates(
        vec![SessionEvent::Seek],
        false,
        false,
        false,
        OnEof::Next,
        t0,
    );
    let r_cross_batch = paused_ctrl.process_session_updates(
        vec![SessionEvent::Ended(true)],
        false,
        false,
        false,
        OnEof::Next,
        t0,
    );
    assert_eq!(r_cross_batch.eof_outcome, EofOutcome::SaveAndSettle);

    let mut audio = PlaybackOrchestrator::new(
        FakeSession {
            kind: Some(Kind::Audio),
            ..Default::default()
        },
        t0,
    );
    assert!(audio.frame_step(true).osd.is_none());
    assert!(!audio.eof_advance_guard.is_active());
    let mut step_ctrl = PlaybackOrchestrator::new(FakeSession::default(), t0);
    let _ = step_ctrl.frame_step(true);
    // An in-flight Position tick before mpv applies FrameStep must not disarm the guard.
    let _ = step_ctrl.process_session_updates(
        vec![SessionEvent::Position(119.9)],
        false,
        false,
        false,
        OnEof::Next,
        t0,
    );
    let r_frame_eof = step_ctrl.process_session_updates(
        vec![SessionEvent::Paused(true), SessionEvent::Ended(true)],
        false,
        false,
        false,
        OnEof::Next,
        t0,
    );
    assert_eq!(r_frame_eof.eof_outcome, EofOutcome::SaveAndSettle);
}

fn episode(resume: f64) -> PlaybackOrchestrator<FakeSession> {
    let mut session = FakeSession {
        local_path: Some(std::env::temp_dir().join("season/01.mp4")),
        ..Default::default()
    };
    session.state.time_pos = 0.;
    let mut ctrl = PlaybackOrchestrator::new(session, Instant::now());
    ctrl.on_media_open_succeeded(PhotoDefault::Fit);
    ctrl.bind_folder_skip(resume, |_| {
        Some(iris_core::store::FolderSkip {
            intro_seconds: 10,
            outro_seconds: 15,
        })
    });
    ctrl
}

fn episode_tick(
    ctrl: &mut PlaybackOrchestrator<FakeSession>,
    mode: OnEof,
    events: Vec<SessionEvent>,
) -> super::PlaybackEventReport {
    ctrl.process_session_updates(events, false, false, false, mode, ctrl.last_stats_refresh)
}

#[test]
fn folder_skip_intro_once_with_later_resume_and_manual_rewind_respected() {
    for resume in [0., 5., 10., 75.] {
        let mut ctrl = episode(resume);
        // mpv can report zero before applying its requested start position.
        episode_tick(
            &mut ctrl,
            OnEof::Next,
            vec![SessionEvent::Loaded, SessionEvent::Position(0.)],
        );
        episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Position(resume)]);
        episode_tick(
            &mut ctrl,
            OnEof::Next,
            vec![SessionEvent::Reconfigured, SessionEvent::Position(1.)],
        );
        let expected = usize::from(resume < 10.);
        assert_eq!(ctrl.session().commands.len(), expected);
        if expected == 1 {
            assert_eq!(ctrl.session().commands, ["SeekAbsolute(10)"]);
        }
        ctrl.seek_absolute(2.);
        for pos in [2., 2.2, 3.] {
            episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Position(pos)]);
        }
        assert_eq!(ctrl.session().commands.len(), expected + 1);
    }
    let mut ctrl = episode(0.);
    ctrl.seek_absolute(3.);
    episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Position(3.)]);
    assert_eq!(ctrl.session().commands, ["SeekAbsolute(3)"]);
    let mut ctrl = episode(0.);
    ctrl.session_mut().fail_next = Some(PlayerActionError::NotSeekable);
    for p in [0., 0.2] {
        episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Position(p)]);
    }
    assert!(ctrl.session().fail_next.is_none() && ctrl.session().commands.is_empty());
}

#[test]
fn folder_skip_outro_waits_for_real_eof_and_obeys_every_mode_once() {
    for mode in OnEof::ALL {
        let mut ctrl = episode(0.);
        ctrl.session_mut().state.loop_file = mode.is_loop_file();
        for p in [164.8, 165., 165.1, 164.9, 165.3] {
            let report = episode_tick(&mut ctrl, mode, vec![SessionEvent::Position(p)]);
            assert_eq!(report.eof_outcome, EofOutcome::None);
            assert!(!report.ended && !report.changes.ended_settled);
        }
        if mode.is_loop_file() {
            assert!(ctrl.session().commands.is_empty());
            continue;
        }
        assert_eq!(ctrl.session().commands, ["SeekAbsolute(180)"]);
        let report = episode_tick(
            &mut ctrl,
            mode,
            vec![SessionEvent::Seek, SessionEvent::Position(180.)],
        );
        assert_eq!(report.eof_outcome, EofOutcome::None);
        let report = episode_tick(&mut ctrl, mode, vec![SessionEvent::Ended(true)]);
        let expected = if mode == OnEof::Pause {
            EofOutcome::SaveAndSettle
        } else {
            EofOutcome::SaveAndStepNext {
                wrap: mode.wraps_on_eof(),
                shuffle: mode == OnEof::Shuffle,
            }
        };
        assert_eq!(report.eof_outcome, expected);
        let repeated = episode_tick(&mut ctrl, mode, vec![SessionEvent::Ended(true)]);
        assert_eq!(repeated.eof_outcome, EofOutcome::None);
    }
}

#[test]
fn folder_skip_user_seek_scrub_pause_step_and_ab_loop_never_force_the_outro() {
    for action in 0..11 {
        let mut ctrl = episode(0.);
        episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Position(164.9)]);
        match action {
            0 => {
                ctrl.seek_absolute(165.1);
            }
            1 => {
                ctrl.seek_relative_step(1., true);
            }
            2 => {
                ctrl.seek_percent(92., true).unwrap();
            }
            3 => {
                ctrl.handle_media_key(MediaKeyInput::Seek(165.1));
            }
            4 => {
                ctrl.frame_step(true);
            }
            5 => {
                ctrl.session_mut().state.paused = true;
            }
            6 => {
                ctrl.session_mut().state.ab_start = Some(20.);
            }
            7 => {
                episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Seek]);
            }
            8 => {
                ctrl.session_mut().state.buffering = true;
            }
            10 => {
                ctrl.session_mut().async_pause = true;
                assert!(ctrl.yield_playback(false));
            }
            _ => {}
        }
        for p in [165.1, 165.2, 166.] {
            let report = ctrl.process_session_updates(
                vec![SessionEvent::Position(p)],
                false,
                false,
                action == 9,
                OnEof::Next,
                Instant::now(),
            );
            assert_eq!(report.eof_outcome, EofOutcome::None);
        }
        assert!(
            !ctrl
                .session()
                .commands
                .iter()
                .any(|c| c == "SeekAbsolute(180)"),
            "action {action}"
        );
    }
}

#[test]
fn folder_skip_rejects_unknown_live_remote_audio_private_and_unusable_ranges() {
    for setup in [
        &(|s: &mut FakeSession| s.kind = None) as &dyn Fn(&mut FakeSession),
        &|s| s.kind = Some(Kind::Photo),
        &|s| s.kind = Some(Kind::Audio),
        &|s| s.local_path = None,
        &|s| s.local_path = Some(std::env::temp_dir().join("unknown.xyz")),
        &|s| s.state.is_live = true,
        &|s| s.share_identity = false,
    ] {
        let mut ctrl = episode(0.);
        setup(ctrl.session_mut());
        ctrl.bind_folder_skip(0., |_| panic!("ineligible media must not read preferences"));
        assert!(ctrl.current_folder_skip().is_none());
    }
    for duration in [f64::NAN, f64::INFINITY, -1., 0., 3., 24., 25., 25.99] {
        let mut ctrl = episode(0.);
        for p in [0., 9.9, 10.1] {
            episode_tick(
                &mut ctrl,
                OnEof::Next,
                vec![SessionEvent::Duration(duration), SessionEvent::Position(p)],
            );
        }
        assert!(ctrl.session().commands.is_empty(), "duration {duration}");
    }
    let mut ctrl = episode(0.);
    episode_tick(
        &mut ctrl,
        OnEof::Next,
        vec![SessionEvent::Seekable(false), SessionEvent::Position(0.)],
    );
    assert!(ctrl.session().commands.is_empty());
}

#[test]
fn folder_skip_adjacent_episodes_do_not_share_crossings_or_late_positions() {
    let mut ctrl = episode(0.);
    episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Position(164.9)]);
    let stale = ctrl.begin_local_load(Some(std::env::temp_dir().join("season/other.mp4")));
    let next = std::env::temp_dir().join("season/02.mp4");
    let generation = ctrl.begin_local_load(Some(next.clone()));
    assert!(!ctrl.accept_prepared_load(stale));
    episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Position(165.1)]);
    assert!(ctrl.session().commands.is_empty());
    assert!(ctrl.accept_prepared_load(generation));
    ctrl.session_mut().local_path = Some(next.clone());
    ctrl.session_mut().loaded = false;
    ctrl.on_media_open_succeeded(PhotoDefault::Fit);
    ctrl.bind_folder_skip(0., |folder| {
        assert_eq!(Some(folder), next.parent());
        Some(iris_core::store::FolderSkip {
            intro_seconds: 6,
            outro_seconds: 15,
        })
    });
    episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Position(165.2)]);
    episode_tick(
        &mut ctrl,
        OnEof::Next,
        vec![SessionEvent::Loaded, SessionEvent::Position(0.)],
    );
    for p in [6., 6.2, 165.3, 6.4] {
        episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Position(p)]);
    }
    assert_eq!(ctrl.session().commands, ["SeekAbsolute(6)"]);
    for p in [164.8, 165.1] {
        episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Position(p)]);
    }
    assert_eq!(
        ctrl.session().commands,
        ["SeekAbsolute(6)", "SeekAbsolute(180)"]
    );
}

#[test]
fn folder_skip_waits_for_seek_barrier_before_accepting_new_crossings() {
    let mut ctrl = episode(0.);
    let tick = |ctrl: &mut PlaybackOrchestrator<FakeSession>, pos| {
        episode_tick(ctrl, OnEof::Next, vec![SessionEvent::Position(pos)]);
    };
    tick(&mut ctrl, 164.6);
    for (id, target) in [(1, 164.8), (2, 160.)] {
        ctrl.seek_absolute(target);
        ctrl.session_mut()
            .state
            .track_submission(&Command::SeekAbsolute(target), id);
    }
    for id in [1, 2] {
        // Ticks before the first reply and ticks following the older seek are both stale.
        tick(&mut ctrl, 164.9);
        tick(&mut ctrl, 165.1);
        assert_eq!(ctrl.session().commands.len(), 2);
        episode_tick(
            &mut ctrl,
            OnEof::Next,
            vec![
                SessionEvent::CommandReply { id, error: 0 },
                SessionEvent::Seek,
            ],
        );
    }
    tick(&mut ctrl, 164.9);
    tick(&mut ctrl, 165.1);
    assert_eq!(
        ctrl.session().commands,
        [
            "SeekAbsolute(164.8)",
            "SeekAbsolute(160)",
            "SeekAbsolute(180)"
        ]
    );
}

#[test]
fn overflow_recovers_resume_after_frame_step_for_folder_skip_and_auto_advance() {
    let mut ctrl = episode(0.);
    ctrl.session_mut().async_pause = true;
    ctrl.frame_step(true);
    episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Paused(true)]);
    assert!(ctrl.toggle_pause().claimed_playback);
    ctrl.session_mut()
        .state
        .track_submission(&Command::TogglePlayback, 1);

    // Both the reply and Paused(false) were lost. The snapshot is the only
    // indication that playback resumed after the single-frame pause.
    ctrl.session_mut().overflow_paused = Some(false);
    let resumed = episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::QueueOverflow]);
    assert!(resumed.changes.pause_or_speed_changed && resumed.became_actively_playing);
    for pos in [164.9, 165.1] {
        episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Position(pos)]);
    }
    assert_eq!(
        ctrl.session().commands,
        ["FrameStep", "TogglePlayback", "SeekAbsolute(180)"]
    );
    let eof = episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Ended(true)]);
    assert!(matches!(
        eof.eof_outcome,
        EofOutcome::SaveAndStepNext { .. }
    ));
}

#[test]
fn overflow_distinguishes_explicit_play_from_the_temporary_frame_unpause() {
    for resume in [false, true] {
        let mut ctrl = episode(0.);
        ctrl.session_mut().async_pause = true;
        ctrl.session_mut().state.paused = true;
        ctrl.frame_step(true);
        ctrl.session_mut()
            .state
            .track_submission(&Command::FrameStep, 1);
        episode_tick(
            &mut ctrl,
            OnEof::Next,
            vec![
                SessionEvent::CommandReply { id: 1, error: 0 },
                SessionEvent::Paused(false),
                SessionEvent::StepObserved {
                    id: 1,
                    waiting_for_pause: true,
                },
            ],
        );
        if resume {
            assert!(ctrl.toggle_pause().claimed_playback);
            ctrl.session_mut()
                .state
                .track_submission(&Command::SetPaused(false), 2);
        }

        // Both snapshots say pause=no. Only explicit Play supersedes the step.
        ctrl.session_mut().overflow_paused = Some(false);
        episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::QueueOverflow]);
        for pos in [164.9, 165.1] {
            episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Position(pos)]);
        }
        let eof = episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Ended(true)]);
        if resume {
            assert_eq!(
                ctrl.session().commands,
                ["FrameStep", "SetPaused(false)", "SeekAbsolute(180)"]
            );
            assert!(matches!(
                eof.eof_outcome,
                EofOutcome::SaveAndStepNext { .. }
            ));
        } else {
            assert_eq!(ctrl.session().commands, ["FrameStep"]);
            assert_eq!(eof.eof_outcome, EofOutcome::SaveAndSettle);
        }
    }
}

#[test]
fn folder_skip_uses_resynced_seekability_after_overflow() {
    for seekable in [true, false] {
        let mut ctrl = episode(0.);
        episode_tick(
            &mut ctrl,
            OnEof::Next,
            vec![SessionEvent::Seekable(!seekable)],
        );
        // Overflow refreshes the session snapshot without emitting another Seekable event.
        ctrl.session_mut().seekable = Some(seekable);
        episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::QueueOverflow]);
        episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Position(0.)]);
        if !seekable {
            assert!(ctrl.session().commands.is_empty());
            episode_tick(
                &mut ctrl,
                OnEof::Next,
                vec![SessionEvent::Seekable(true), SessionEvent::Position(0.2)],
            );
        }
        assert_eq!(ctrl.session().commands, ["SeekAbsolute(10)"]);
    }
}

#[test]
fn folder_skip_does_not_join_position_samples_across_an_overflow() {
    let mut ctrl = episode(0.);
    episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Position(164.9)]);
    let report = episode_tick(
        &mut ctrl,
        OnEof::Next,
        vec![SessionEvent::Position(165.1), SessionEvent::QueueOverflow],
    );
    assert!(report.position.is_none());
    episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Position(165.2)]);
    assert!(ctrl.session().commands.is_empty());
}

#[test]
fn folder_skip_recovers_when_a_seek_is_lost_or_fails_without_a_seek_event() {
    for recovery in [
        SessionEvent::QueueOverflow,
        SessionEvent::CommandReply { id: 1, error: -1 },
    ] {
        let mut ctrl = episode(0.);
        ctrl.seek_absolute(160.);
        ctrl.session_mut()
            .state
            .track_submission(&Command::SeekAbsolute(160.), 1);
        episode_tick(&mut ctrl, OnEof::Next, vec![recovery]);
        for pos in [164.9, 165.1] {
            episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Position(pos)]);
        }
        assert_eq!(
            ctrl.session().commands,
            ["SeekAbsolute(160)", "SeekAbsolute(180)"]
        );
    }
}

#[test]
fn exclusive_playback_became_actively_playing_edge_detection_and_guards() {
    let now = Instant::now();

    // Pure predicate covers Video/Audio vs Photo/Idle/Unloaded/Paused/Ended.
    let active_state = PlaybackState {
        paused: false,
        ended: false,
        ..Default::default()
    };
    assert!(is_actively_playing(Some(Kind::Video), true, &active_state));
    assert!(is_actively_playing(Some(Kind::Audio), true, &active_state));
    assert!(!is_actively_playing(Some(Kind::Photo), true, &active_state));
    assert!(!is_actively_playing(None, true, &active_state));
    assert!(!is_actively_playing(
        Some(Kind::Video),
        false,
        &active_state
    ));
    assert!(!is_actively_playing(
        Some(Kind::Video),
        true,
        &PlaybackState {
            paused: true,
            ..active_state.clone()
        }
    ));
    assert!(!is_actively_playing(
        Some(Kind::Audio),
        true,
        &PlaybackState {
            ended: true,
            ..active_state
        }
    ));

    // Edge-triggered on Opening -> Loaded for Video and Audio; does not re-fire while playing.
    for kind in [Kind::Video, Kind::Audio] {
        let mut session = FakeSession {
            kind: Some(kind),
            ..Default::default()
        };
        session.loaded = false;
        session.state.paused = false;
        let mut ctrl = PlaybackOrchestrator::new(session, now);
        assert!(!ctrl.is_actively_playing());

        let loaded = ctrl.session_events(vec![SessionEvent::Loaded], now);
        assert!(loaded.became_actively_playing);
        assert!(ctrl.is_actively_playing());
        assert!(ctrl.view().is_actively_playing());

        let tick = ctrl.session_events(
            vec![SessionEvent::Position(25.0), SessionEvent::Volume(70.0)],
            now,
        );
        assert!(!tick.became_actively_playing);

        // Paused -> Unpaused fires edge exactly once.
        let paused = ctrl.session_events(vec![SessionEvent::Paused(true)], now);
        assert!(!paused.became_actively_playing);

        let resumed = ctrl.session_events(vec![SessionEvent::Paused(false)], now);
        assert!(resumed.became_actively_playing);

        let redundant_unpause = ctrl.session_events(vec![SessionEvent::Paused(false)], now);
        assert!(!redundant_unpause.became_actively_playing);
    }

    // Photo, paused-on-open, Ended, and media_load_pending never fire became_actively_playing.
    let mut photo_session = FakeSession {
        kind: Some(Kind::Photo),
        ..Default::default()
    };
    photo_session.loaded = false;
    let mut photo_ctrl = PlaybackOrchestrator::new(photo_session, now);
    assert!(
        !photo_ctrl
            .process_session_updates(
                vec![SessionEvent::Loaded],
                false,
                false,
                false,
                OnEof::Pause,
                now,
            )
            .became_actively_playing
    );

    let mut paused_open = FakeSession {
        loaded: false,
        ..Default::default()
    };
    paused_open.state.paused = true;
    let mut paused_ctrl = PlaybackOrchestrator::new(paused_open, now);
    assert!(!paused_ctrl.should_claim_playback_after_open(false));
    assert!(
        !paused_ctrl
            .process_session_updates(
                vec![SessionEvent::Loaded],
                false,
                false,
                false,
                OnEof::Pause,
                now,
            )
            .became_actively_playing
    );

    let mut ended_session = FakeSession::default();
    ended_session.state.ended = true;
    ended_session.state.paused = true;
    let mut ended_ctrl = PlaybackOrchestrator::new(ended_session, now);
    assert!(
        !ended_ctrl
            .process_session_updates(
                vec![SessionEvent::Paused(false)],
                false,
                false,
                false,
                OnEof::Pause,
                now,
            )
            .became_actively_playing
    );

    let mut pending_session = FakeSession::default();
    pending_session.state.paused = true;
    let mut pending_ctrl = PlaybackOrchestrator::new(pending_session, now);
    assert!(
        !pending_ctrl
            .process_session_updates(
                vec![SessionEvent::Paused(false)],
                true,
                false,
                false,
                OnEof::Pause,
                now,
            )
            .became_actively_playing
    );
}

#[test]
fn exclusive_playback_yield_silently_pauses_timed_media_and_ignores_non_playable() {
    let now = Instant::now();

    for kind in [Kind::Video, Kind::Audio] {
        let mut ctrl = PlaybackOrchestrator::new(
            FakeSession {
                kind: Some(kind),
                async_pause: true,
                ..Default::default()
            },
            now,
        );
        assert!(ctrl.holds_active_playback_claim());
        assert!(ctrl.yield_playback(false));
        assert_eq!(ctrl.session().commands, ["SetPaused(true)"]);
        assert!(!ctrl.holds_active_playback_claim());
        assert!(!ctrl.can_engage_temporary_speed_boost());
        // Calling yield again while already yielded is an idempotent no-op.
        assert!(!ctrl.yield_playback(false));
        assert_eq!(ctrl.session().commands, ["SetPaused(true)"]);
    }

    // Photo, Idle, Failed, Paused, and Ended are strict no-ops.
    for setup in [
        &(|s: &mut FakeSession| s.kind = Some(Kind::Photo)) as &dyn Fn(&mut FakeSession),
        &|s: &mut FakeSession| s.kind = None,
        &|s: &mut FakeSession| s.failed = true,
        &|s: &mut FakeSession| s.state.paused = true,
        &|s: &mut FakeSession| s.state.ended = true,
    ] {
        let mut session = FakeSession {
            async_pause: true,
            ..Default::default()
        };
        setup(&mut session);
        let mut ctrl = PlaybackOrchestrator::new(session, now);
        assert!(!ctrl.yield_playback(false));
        assert!(ctrl.session().commands.is_empty());
    }

    // Pending still photo preparation is also ignored when current media is a photo.
    let mut photo_ctrl = PlaybackOrchestrator::new(
        FakeSession {
            kind: Some(Kind::Photo),
            ..Default::default()
        },
        now,
    );
    let _ = photo_ctrl.begin_local_load(Some(PathBuf::from("still.jpg")));
    assert!(!photo_ctrl.yield_playback(true));
    assert!(photo_ctrl.session().commands.is_empty());
}

#[test]
fn yielded_window_saves_eof_without_advancing_or_seeking_before_pause_ack() {
    for events in [
        vec![SessionEvent::Ended(true)],
        vec![
            SessionEvent::CommandReply { id: 7, error: 0 },
            SessionEvent::Paused(true),
            SessionEvent::Ended(true),
        ],
        vec![SessionEvent::QueueOverflow],
    ] {
        let mut ctrl = episode(0.);
        ctrl.session_mut().async_pause = true;
        assert!(ctrl.yield_playback(false));
        ctrl.session_mut()
            .state
            .track_submission(&Command::SetPaused(true), 7);
        episode_tick(&mut ctrl, OnEof::Next, vec![SessionEvent::Position(0.25)]);
        assert_eq!(ctrl.session().commands, ["SetPaused(true)"]);
        ctrl.session_mut().overflow_at_eof = true;
        let report = episode_tick(&mut ctrl, OnEof::Next, events);
        assert_eq!(report.eof_outcome, EofOutcome::SaveAndSettle);
        assert!(!report.should_flush_progress);
    }
}

#[test]
fn exclusive_playback_slow_load_and_opening_yield_prevent_hijack() {
    let now = Instant::now();

    // Race A1: yielded while local media preparation is still pending (`media_load_pending == true`).
    let mut ctrl = PlaybackOrchestrator::new(
        FakeSession {
            kind: None,
            async_pause: true,
            ..Default::default()
        },
        now,
    );
    ctrl.session_mut().loaded = false;
    let gen1 = ctrl.begin_local_load(Some(PathBuf::from("slow.mp4")));
    assert!(ctrl.yield_playback(true));
    assert!(!ctrl.yield_playback(true));
    assert!(ctrl.accept_prepared_load(gen1));
    // Simulate `Session::open` moving to `Opening` with `pause = no`.
    ctrl.session_mut().kind = Some(Kind::Video);
    ctrl.session_mut().loaded = false;
    ctrl.session_mut().state.paused = false;
    ctrl.on_media_open_succeeded(PhotoDefault::Fit);
    assert_eq!(ctrl.session().commands, ["SetPaused(true)"]);
    assert!(!ctrl.should_claim_playback_after_open(false));
    assert!(!ctrl.holds_active_playback_claim());

    // Even if `Loaded` arrives before mpv's `Paused(true)` ack, it must NOT claim playback.
    let loaded = ctrl.session_events(vec![SessionEvent::Loaded], now);
    assert!(!loaded.became_actively_playing);
    let paused = ctrl.session_events(vec![SessionEvent::Paused(true)], now);
    assert!(!paused.became_actively_playing);

    // Race A2: yielded while `Opening` (`media_load_pending == false`, `loaded == false`).
    let gen2 = ctrl.begin_remote_load();
    assert!(ctrl.accept_prepared_load(gen2));
    ctrl.session_mut().kind = Some(Kind::Audio);
    ctrl.session_mut().loaded = false;
    ctrl.session_mut().state.paused = false;
    ctrl.session_mut().commands.clear();
    ctrl.on_media_open_succeeded(PhotoDefault::Fit);
    assert!(ctrl.should_claim_playback_after_open(false));
    assert!(ctrl.yield_playback(false));
    assert_eq!(ctrl.session().commands, ["SetPaused(true)"]);
    assert!(!ctrl.should_claim_playback_after_open(false));
    assert!(
        !ctrl
            .process_session_updates(
                vec![SessionEvent::Loaded],
                false,
                false,
                false,
                OnEof::Pause,
                now,
            )
            .became_actively_playing
    );
    let _ = ctrl.session_events(vec![SessionEvent::Paused(true)], now);

    // Race A3: a brand-new user open clears stale yield state and claims playback cleanly.
    let gen3 = ctrl.begin_local_load(Some(PathBuf::from("fresh.mp4")));
    assert!(ctrl.accept_prepared_load(gen3));
    ctrl.session_mut().kind = Some(Kind::Video);
    ctrl.session_mut().loaded = false;
    ctrl.session_mut().state.paused = false;
    ctrl.session_mut().commands.clear();
    ctrl.on_media_open_succeeded(PhotoDefault::Fit);
    assert!(ctrl.session().commands.is_empty());
    assert!(ctrl.should_claim_playback_after_open(false));
    assert!(
        ctrl.process_session_updates(
            vec![SessionEvent::Loaded],
            false,
            false,
            false,
            OnEof::Pause,
            now,
        )
        .became_actively_playing
    );

    // Race A4: GPU reset recovery while yielded re-asserts pause if backend reloaded unpaused.
    assert!(ctrl.yield_playback(false));
    ctrl.session_mut().commands.clear();
    assert!(ctrl.recover_after_gpu_reset(
        ctrl.load_generation(),
        false,
        &Settings::default(),
        0.0,
        [0.0, 0.0],
    ));
    assert_eq!(ctrl.session().commands, ["SetPaused(true)"]);
}

#[test]
fn yielded_open_recovers_rejected_pause_and_late_unpause_until_explicit_play() {
    let now = Instant::now();
    for opening in [false, true] {
        let mut ctrl = PlaybackOrchestrator::new(
            FakeSession {
                loaded: false,
                async_pause: true,
                ..Default::default()
            },
            now,
        );
        if opening {
            ctrl.session_mut().fail_next = Some(PlayerActionError::NotSeekable);
            assert!(ctrl.yield_playback(false));
        } else {
            ctrl.session_mut().kind = None;
            let generation = ctrl.begin_remote_load();
            assert!(ctrl.yield_playback(true));
            assert!(ctrl.accept_prepared_load(generation));
            ctrl.session_mut().kind = Some(Kind::Audio);
            ctrl.session_mut().fail_next = Some(PlayerActionError::NotSeekable);
            ctrl.on_media_open_succeeded(PhotoDefault::Fit);
        }
        assert!(
            !ctrl
                .session_events(vec![SessionEvent::Loaded], now)
                .became_actively_playing
        );
        assert_eq!(ctrl.session().commands, ["SetPaused(true)"]);

        // Failure and reconfiguration in the same batch must not retire the retry.
        ctrl.session_mut()
            .state
            .track_submission(&Command::SetPaused(true), 5);
        ctrl.session_events(
            vec![
                SessionEvent::CommandReply { id: 5, error: -1 },
                SessionEvent::Reconfigured,
            ],
            now,
        );
        ctrl.session_events(vec![SessionEvent::Paused(false)], now);
        assert_eq!(ctrl.session().commands.len(), 2);
        ctrl.session_events(vec![SessionEvent::Paused(true)], now);
        let late = ctrl.session_events(vec![SessionEvent::Paused(false)], now);
        assert!(!late.became_actively_playing);
        assert_eq!(ctrl.session().commands.len(), 3);
        assert!(ctrl.toggle_pause().claimed_playback);
        ctrl.session_events(
            vec![SessionEvent::Paused(false), SessionEvent::Reconfigured],
            now,
        );
        assert_eq!(ctrl.session().commands.last().unwrap(), "SetPaused(false)");
        assert!(ctrl.holds_active_playback_claim());
    }
}

#[test]
fn exclusive_playback_rapid_unpause_yield_and_explicit_resume_reclaim() {
    let now = Instant::now();
    let mut session = FakeSession {
        async_pause: true,
        ..Default::default()
    };
    session.state.paused = true;
    let mut ctrl = PlaybackOrchestrator::new(session, now);

    // Race B: Window 1 sends unpause (`TogglePlayback`), then before mpv emits `Paused(false)`,
    // Window 2 yields Window 1 (`SetPaused(true)`). Stale `Paused(false)` must NOT claim back!
    let unpause = ctrl.toggle_pause();
    assert!(unpause.error.is_none());
    assert!(unpause.claimed_playback);
    assert_eq!(unpause.osd.as_deref(), Some("播放"));
    assert!(ctrl.holds_active_playback_claim());
    assert!(ctrl.session().state().paused); // async mpv hasn't acked yet

    assert!(ctrl.yield_playback(false));
    assert_eq!(
        ctrl.session().commands,
        ["TogglePlayback", "SetPaused(true)"]
    );
    assert!(!ctrl.holds_active_playback_claim());

    // Unrelated events before `Paused(false)` must NOT clear yield suppression.
    let _ = ctrl.session_events(vec![SessionEvent::Volume(65.0)], now);
    // Stale `Paused(false)` arrives first -> suppressed!
    let stale_unpause = ctrl.session_events(vec![SessionEvent::Paused(false)], now);
    assert!(!stale_unpause.became_actively_playing);
    // Matching `Paused(true)` arrives -> clears yield state cleanly.
    let ack_pause = ctrl.session_events(vec![SessionEvent::Paused(true)], now);
    assert!(!ack_pause.became_actively_playing);

    // Rapid double-tap Space (unpause then pause before mpv acks) suppresses stale `Paused(false)`.
    ctrl.session_mut().commands.clear();
    assert!(ctrl.toggle_pause().claimed_playback);
    let pause_tap = ctrl.toggle_pause();
    assert!(!pause_tap.claimed_playback);
    assert_eq!(pause_tap.osd.as_deref(), Some("暂停"));
    assert_eq!(
        ctrl.session().commands,
        ["TogglePlayback", "SetPaused(true)"]
    );
    assert!(
        !ctrl
            .process_session_updates(
                vec![SessionEvent::Paused(false)],
                false,
                false,
                false,
                OnEof::Pause,
                now,
            )
            .became_actively_playing
    );
    let _ = ctrl.session_events(vec![SessionEvent::Paused(true)], now);

    // Explicit `toggle_pause` while a yield `SetPaused(true)` is still in flight uses idempotent
    // `SetPaused(false)`, clears yield state, and claims playback immediately.
    let _ = ctrl.session_events(vec![SessionEvent::Paused(false)], now);
    assert!(ctrl.yield_playback(false));
    ctrl.session_mut().commands.clear();
    let reclaim = ctrl.toggle_pause();
    assert!(reclaim.claimed_playback);
    assert_eq!(reclaim.osd.as_deref(), Some("播放"));
    assert_eq!(ctrl.session().commands, ["SetPaused(false)"]);
    assert!(ctrl.holds_active_playback_claim());
    // Stale `Paused(true)` from the prior yield must not drop `unpause_pending`, so a new sibling
    // yield arriving before `Paused(false)` still sends `SetPaused(true)`.
    let _ = ctrl.session_events(vec![SessionEvent::Paused(true)], now);
    assert!(ctrl.holds_active_playback_claim());
    assert!(ctrl.yield_playback(false));
    assert_eq!(
        ctrl.session().commands,
        ["SetPaused(false)", "SetPaused(true)"]
    );
    let _ = ctrl.session_events(
        vec![SessionEvent::Paused(false), SessionEvent::Paused(true)],
        now,
    );

    // `replay_current` from EOF clears yield and claims playback; mid-track seek does not claim.
    ctrl.session_mut().state.ended = true;
    ctrl.session_mut().commands.clear();
    let replay_eof = ctrl.replay_current();
    assert!(replay_eof.claimed_playback);
    assert_eq!(ctrl.session().commands, ["SetPaused(false)"]);
    let _ = ctrl.session_events(
        vec![SessionEvent::Ended(false), SessionEvent::Paused(false)],
        now,
    );
    let replay_mid = ctrl.replay_current();
    assert!(!replay_mid.claimed_playback);

    // Media keys: Play / Toggle unpausing claims playback and clears yield; Pause / Seek / Photo do not.
    assert!(ctrl.yield_playback(false));
    assert!(matches!(
        ctrl.handle_media_key(MediaKeyInput::Play),
        MediaKeyOutcome::Executed {
            claimed_playback: true
        }
    ));
    assert!(matches!(
        ctrl.handle_media_key(MediaKeyInput::Seek(10.0)),
        MediaKeyOutcome::Executed {
            claimed_playback: false
        }
    ));
    assert!(matches!(
        ctrl.handle_media_key(MediaKeyInput::Toggle),
        MediaKeyOutcome::Executed {
            claimed_playback: false
        }
    ));
    let _ = ctrl.session_events(vec![SessionEvent::Paused(true)], now);
    assert!(matches!(
        ctrl.handle_media_key(MediaKeyInput::Toggle),
        MediaKeyOutcome::Executed {
            claimed_playback: true
        }
    ));

    // Photo never claims playback from `toggle_pause` or media keys.
    let mut photo_ctrl = PlaybackOrchestrator::new(
        FakeSession {
            kind: Some(Kind::Photo),
            ..Default::default()
        },
        now,
    );
    photo_ctrl.session_mut().state.paused = true;
    assert!(!photo_ctrl.toggle_pause().claimed_playback);
    photo_ctrl.session_mut().state.paused = true;
    assert!(matches!(
        photo_ctrl.handle_media_key(MediaKeyInput::Play),
        MediaKeyOutcome::Executed {
            claimed_playback: false
        }
    ));
}

#[test]
fn on_media_open_failed_symmetrically_clears_playback_claim_state() {
    let now = Instant::now();

    // Case 1: Yielded with `awaiting_pause_ack: true` (e.g. sibling yielded while prior video
    // was active, then a new media open fails before `Paused(true)` arrives).
    let mut ctrl = PlaybackOrchestrator::new(
        FakeSession {
            kind: Some(Kind::Video),
            async_pause: true,
            ..Default::default()
        },
        now,
    );
    assert!(ctrl.yield_playback(false));
    assert!(matches!(
        ctrl.playback_claim_state(),
        PlaybackClaimState::Yielded {
            awaiting_pause_ack: true,
            ..
        }
    ));
    let _ = ctrl.on_media_open_failed(now);
    assert_eq!(
        ctrl.playback_claim_state(),
        PlaybackClaimState::Active,
        "on_media_open_failed must clear Yielded awaiting_pause_ack symmetrically"
    );
    // Subsequent Loaded on a fresh timed session must NOT be suppressed by stale yield state.
    ctrl.session_mut().loaded = false;
    ctrl.session_mut().state.paused = false;
    let loaded = ctrl.session_events(vec![SessionEvent::Loaded], now);
    assert!(loaded.became_actively_playing);

    // Case 2: `UnpausePending` must also be cleared symmetrically on `on_media_open_failed`.
    let mut session2 = FakeSession {
        kind: Some(Kind::Video),
        async_pause: true,
        ..Default::default()
    };
    session2.state.paused = true;
    let mut ctrl2 = PlaybackOrchestrator::new(session2, now);
    assert!(ctrl2.toggle_pause().claimed_playback);
    assert_eq!(
        ctrl2.playback_claim_state(),
        PlaybackClaimState::UnpausePending
    );
    let _ = ctrl2.on_media_open_failed(now);
    assert_eq!(
        ctrl2.playback_claim_state(),
        PlaybackClaimState::Active,
        "on_media_open_failed must clear UnpausePending symmetrically"
    );
    assert!(!ctrl2.holds_active_playback_claim());
}

#[test]
fn explicit_media_keys_never_toggle_a_backend_that_already_reached_the_target() {
    let mut ctrl = PlaybackOrchestrator::new(
        FakeSession {
            kind: Some(Kind::Audio),
            loaded: true,
            ..Default::default()
        },
        Instant::now(),
    );
    ctrl.handle_media_key(MediaKeyInput::Pause);
    ctrl.handle_media_key(MediaKeyInput::Play);
    assert_eq!(
        ctrl.session().commands,
        ["SetPaused(true)", "SetPaused(false)"]
    );
}

#[test]
fn temporary_unpause_for_one_frame_neither_claims_playback_nor_inverts_play() {
    for key in [MediaKeyInput::Play, MediaKeyInput::Toggle] {
        let mut session = FakeSession {
            kind: Some(Kind::Video),
            loaded: true,
            ..Default::default()
        };
        session.state.paused = false;
        session.state.seek_status = iris_core::player::SeekStatus::AwaitingFramePause;
        let mut ctrl = PlaybackOrchestrator::new(session, Instant::now());
        assert!(!ctrl.is_actively_playing());
        assert!(!ctrl.holds_active_playback_claim());
        assert!(!ctrl.yield_playback(false));
        assert!(matches!(
            ctrl.handle_media_key(key),
            MediaKeyOutcome::Executed {
                claimed_playback: true
            }
        ));
        assert_eq!(ctrl.session().commands, ["SetPaused(false)"]);
    }
}

#[test]
fn canonical_effectively_paused_matches_across_toggle_media_key_and_plugin_toggle() {
    let now = Instant::now();
    let mut session = FakeSession {
        kind: Some(Kind::Video),
        async_pause: true,
        ..Default::default()
    };
    session.state.paused = true;
    let mut ctrl = PlaybackOrchestrator::new(session, now);

    // Arm `UnpausePending`, then mark `ended = true`.
    assert!(ctrl.toggle_pause().claimed_playback);
    assert_eq!(
        ctrl.playback_claim_state(),
        PlaybackClaimState::UnpausePending
    );
    ctrl.session_mut().state.ended = true;

    // The same predicate drives plugin toggles, handoff and the media keys.
    assert!(
        ctrl.playback_claim_state()
            .is_effectively_paused(ctrl.session().state())
    );

    ctrl.session_mut().commands.clear();
    let key_out = ctrl.handle_media_key(MediaKeyInput::Play);
    assert!(matches!(
        key_out,
        MediaKeyOutcome::Executed {
            claimed_playback: true
        }
    ));
    assert_eq!(ctrl.session().commands, ["SetPaused(false)"]);
}

#[test]
fn yield_on_in_flight_load_survives_old_video_paused_ack_pre_loaded_pause_and_explicit_pause() {
    let now = Instant::now();
    // Case 1: Window A plays Video 1 and starts preparing Video 2 -> sibling claims playback ->
    // Video 1's Paused(true) ack arrives BEFORE Video 2 commits -> Video 2 must still stay paused!
    let mut ctrl = PlaybackOrchestrator::new(
        FakeSession {
            kind: Some(Kind::Video),
            loaded: true,
            async_pause: true,
            ..Default::default()
        },
        now,
    );
    let gen2 = ctrl.begin_local_load(Some(PathBuf::from("video2.mp4")));
    assert!(ctrl.yield_playback(true));
    assert_eq!(
        ctrl.playback_claim_state(),
        PlaybackClaimState::Yielded {
            load_generation: Some(gen2),
            awaiting_pause_ack: true,
        }
    );
    // Video 1's Paused(true) arrives before Video 2 commits.
    let _ = ctrl.process_session_updates(
        vec![SessionEvent::Paused(true)],
        true,
        false,
        false,
        OnEof::Pause,
        now,
    );
    // Only `awaiting_pause_ack` clears; `load_generation: Some(gen2)` MUST survive!
    assert_eq!(
        ctrl.playback_claim_state(),
        PlaybackClaimState::Yielded {
            load_generation: Some(gen2),
            awaiting_pause_ack: false,
        }
    );
    // Video 2 commits -> `accept_prepared_load` carries yield forward onto committed generation,
    // and `on_media_open_succeeded` pauses Video 2 instead of stealing playback back.
    assert!(ctrl.accept_prepared_load(gen2));
    ctrl.session_mut().commands.clear();
    ctrl.session_mut().loaded = false;
    ctrl.session_mut().state.paused = false;
    ctrl.on_media_open_succeeded(PhotoDefault::Fit);
    assert_eq!(ctrl.session().commands, ["SetPaused(true)"]);
    assert!(!ctrl.should_claim_playback_after_open(false));
    assert!(!ctrl.holds_active_playback_claim());

    // Case 2: Pre-`Loaded` `Paused(true)` on the yielded new video clears only `awaiting_pause_ack`,
    // keeping `load_generation` intact so the subsequent `Loaded` event still suppresses claim.
    let committed_gen = ctrl.load_generation();
    let _ = ctrl.session_events(vec![SessionEvent::Paused(true)], now);
    assert_eq!(
        ctrl.playback_claim_state(),
        PlaybackClaimState::Yielded {
            load_generation: Some(committed_gen),
            awaiting_pause_ack: false,
        }
    );
    // A repeated pause while the new load is yielded preserves its generation.
    ctrl.session_mut().state.paused = false;
    for _ in 0..2 {
        assert!(!ctrl.playback_claim.record_pause_intent(&ctrl.session, true));
        assert_eq!(
            ctrl.playback_claim_state(),
            PlaybackClaimState::Yielded {
                load_generation: Some(committed_gen),
                awaiting_pause_ack: true,
            }
        );
    }
    // Simulate a late unpaused Loaded event -> still suppressed by preserved `load_generation`!
    ctrl.session_mut().state.paused = false;
    let loaded = ctrl.session_events(vec![SessionEvent::Loaded], now);
    assert!(!loaded.became_actively_playing);
}

#[test]
fn sticky_osd_flags_error_stop_resets_and_cancelled_load_folder_skip() {
    let t0 = Instant::now();
    // 1. Failed cycle_subtitle_track / cycle_audio_track never latch deferred OSD flags.
    let mut ctrl = PlaybackOrchestrator::new(
        FakeSession {
            tracks: vec![
                test_track(TrackKind::Audio, 1, "Main", "en", "aac", true),
                test_track(TrackKind::Audio, 2, "Alt", "ja", "aac", false),
                test_track(TrackKind::Sub, 1, "EN", "en", "srt", true),
            ],
            ..Default::default()
        },
        t0,
    );
    ctrl.session_mut().fail_next = Some(PlayerActionError::NotSeekable);
    assert!(ctrl.cycle_subtitle_track().error.is_some());
    assert!(!ctrl.deferred_osd.sub);
    ctrl.session_mut().fail_next = Some(PlayerActionError::NotSeekable);
    assert!(ctrl.cycle_audio_track().error.is_some());
    assert!(!ctrl.deferred_osd.audio);

    // 2. `deferred_osd.volume` is cleared on open_succeeded, open_failed, stopped, and Error.
    ctrl.set_volume(65.0, t0);
    assert!(ctrl.deferred_osd.volume.is_some());
    ctrl.on_media_open_succeeded(PhotoDefault::Actual);
    assert!(ctrl.deferred_osd.volume.is_none());

    // 3. `on_media_open_failed` symmetrically clears pending_photo_actual, cached_stats,
    //    subtitle_track_revisions, and deferred_osd.volume.
    ctrl.session_mut().kind = Some(Kind::Photo);
    ctrl.on_media_open_succeeded(PhotoDefault::Actual);
    ctrl.refresh_cached_stats(true, t0);
    ctrl.set_volume(55.0, t0);
    let base_rev = ctrl.subtitle_track_revision(1);
    let bumped_rev = ctrl.bump_subtitle_track_revision(1);
    assert!(bumped_rev > base_rev);
    assert!(ctrl.cached_stats().is_some());
    let _ = ctrl.on_media_open_failed(t0);
    assert!(!ctrl.take_pending_photo_actual());
    assert!(ctrl.cached_stats().is_none());
    assert_eq!(ctrl.subtitle_track_revision(1), 1);
    assert!(ctrl.deferred_osd.volume.is_none());

    // 4. Runtime `SessionEvent::Error` clears deferred OSD, speed_ramp, eof_advance_guard, and folder_playback.
    let mut err_ctrl = episode(0.);
    err_ctrl.session_mut().tracks = vec![
        test_track(TrackKind::Audio, 1, "Main", "ja", "aac", true),
        test_track(TrackKind::Audio, 3, "Alt", "en", "aac", false),
        test_track(TrackKind::Sub, 2, "EN", "en", "srt", true),
    ];
    let _ = err_ctrl.cycle_audio_track();
    let _ = err_ctrl.cycle_subtitle_track();
    let _ = err_ctrl.set_volume(50.0, t0);
    let _ = err_ctrl.step_speed_shortcut(1, SpeedStep::Cents1, t0);
    assert!(err_ctrl.current_folder_skip().is_some());
    assert!(err_ctrl.deferred_osd.audio && err_ctrl.deferred_osd.sub);
    assert!(err_ctrl.deferred_osd.volume.is_some() && err_ctrl.speed_ramp.is_some());
    let _ = err_ctrl.process_session_updates(
        vec![SessionEvent::Error(-13)],
        false,
        false,
        false,
        OnEof::Next,
        t0,
    );
    assert!(!err_ctrl.deferred_osd.audio && !err_ctrl.deferred_osd.sub);
    assert!(err_ctrl.deferred_osd.volume.is_none());
    assert!(err_ctrl.speed_ramp.is_none());
    assert!(err_ctrl.current_folder_skip().is_none());

    // 5. Starting a load for Video B and cancelling it MUST keep FolderPlayback alive for Video A!
    let mut skip_ctrl = episode(0.);
    episode_tick(
        &mut skip_ctrl,
        OnEof::Next,
        vec![SessionEvent::Position(164.8)],
    );
    let _pending_b = skip_ctrl.begin_local_load(Some(std::env::temp_dir().join("season/02.mp4")));
    // While Video B is loading, outro skip is paused.
    episode_tick(
        &mut skip_ctrl,
        OnEof::Next,
        vec![SessionEvent::Position(165.1)],
    );
    assert!(skip_ctrl.session().commands.is_empty());
    // Cancel Video B -> Video A is still playing and FolderPlayback stays bound!
    assert!(skip_ctrl.cancel_in_flight_load(false));
    assert!(skip_ctrl.current_folder_skip().is_some());
    episode_tick(
        &mut skip_ctrl,
        OnEof::Next,
        vec![SessionEvent::Position(164.9)],
    );
    episode_tick(
        &mut skip_ctrl,
        OnEof::Next,
        vec![SessionEvent::Position(165.1)],
    );
    assert_eq!(skip_ctrl.session().commands, ["SeekAbsolute(180)"]);
}

#[test]
fn pause_waits_for_seek_or_frame_confirmation_before_saving_progress() {
    let seek = || Command::SeekAbsolute(120.);
    for (command, completion) in [
        (
            seek(),
            vec![
                SessionEvent::CommandReply { id: 7, error: 0 },
                SessionEvent::Seek,
                SessionEvent::Position(120.),
            ],
        ),
        (
            seek(),
            vec![SessionEvent::CommandReply { id: 7, error: -1 }],
        ),
        (
            Command::FrameBackStep,
            vec![SessionEvent::StepObserved {
                id: 7,
                waiting_for_pause: false,
            }],
        ),
    ] {
        let mut ctrl = episode(10.);
        ctrl.session_mut().state.track_submission(&command, 7);
        let early = vec![SessionEvent::Position(12.), SessionEvent::Paused(true)];
        assert!(!episode_tick(&mut ctrl, OnEof::Pause, early).should_flush_progress);
        assert!(episode_tick(&mut ctrl, OnEof::Pause, completion).should_flush_progress);
        let repeated = episode_tick(&mut ctrl, OnEof::Pause, vec![SessionEvent::Paused(true)]);
        assert!(!repeated.should_flush_progress);
    }
}

#[test]
fn event_driven_progress_flush_triggers_on_pause_and_settled_seek_only() {
    let t0 = Instant::now();
    let mut sess = FakeSession {
        local_path: Some(PathBuf::from("/tmp/movie.mkv")),
        ..Default::default()
    };
    sess.state.duration = 200.0;
    sess.state.paused = false;
    let mut ctrl = PlaybackOrchestrator::new(sess, t0);

    // 1. Steady-state playback ticks across 60 seconds never request a progress flush.
    for step in 1..=60 {
        let now = t0 + Duration::from_secs(step);
        let report = ctrl.session_events(
            vec![
                SessionEvent::Position(step as f64),
                SessionEvent::CacheEnd(Some(step as f64 + 18.0)),
            ],
            now,
        );
        assert!(
            !report.should_flush_progress,
            "steady playback tick at {step}s must not trigger records.tsv flush"
        );
    }

    // 2. Transitioning playing -> paused flushes once; redundant Paused(true) and unpause do not.
    let paused = ctrl.session_events(
        vec![SessionEvent::Paused(true)],
        t0 + Duration::from_secs(61),
    );
    assert!(paused.should_flush_progress);
    let redundant_pause = ctrl.session_events(
        vec![SessionEvent::Paused(true)],
        t0 + Duration::from_secs(62),
    );
    assert!(!redundant_pause.should_flush_progress);
    let unpaused = ctrl.session_events(
        vec![SessionEvent::Paused(false)],
        t0 + Duration::from_secs(63),
    );
    assert!(!unpaused.should_flush_progress);

    // 3. Split seek batches: `[Position(old), Seek]` waits for post-seek `Position`, then flushes once.
    let pre_seek = ctrl.session_events(
        vec![SessionEvent::Position(63.5), SessionEvent::Seek],
        t0 + Duration::from_secs(64),
    );
    assert!(
        !pre_seek.should_flush_progress,
        "pre-seek position before Seek must not flush stale timestamp"
    );
    let post_seek = ctrl.session_events(
        vec![SessionEvent::Position(110.0)],
        t0 + Duration::from_secs(65),
    );
    assert!(post_seek.should_flush_progress);
    let after_seek = ctrl.session_events(
        vec![SessionEvent::Position(110.5)],
        t0 + Duration::from_secs(66),
    );
    assert!(!after_seek.should_flush_progress);

    // 4. Same-batch `[Seek, Position(new)]` flushes immediately.
    let same_batch_seek = ctrl.session_events(
        vec![SessionEvent::Seek, SessionEvent::Position(125.0)],
        t0 + Duration::from_secs(67),
    );
    assert!(same_batch_seek.should_flush_progress);

    // 5. Timeline scrub drag (`scrub_seeking == true`) suppresses flushes during drag,
    //    then flushes once on release (either via final exact seek or next settled tick).
    for pos in [130.0, 140.0, 150.0] {
        let drag = ctrl.process_session_updates(
            vec![SessionEvent::Seek, SessionEvent::Position(pos)],
            false,
            false,
            true,
            OnEof::Pause,
            t0 + Duration::from_secs(68),
        );
        assert!(
            !drag.should_flush_progress,
            "scrub drag at {pos}s must not write records.tsv"
        );
    }
    let settled_after_drag = ctrl.session_events(
        vec![SessionEvent::Position(150.1)],
        t0 + Duration::from_secs(69),
    );
    assert!(settled_after_drag.should_flush_progress);
    assert!(
        !ctrl
            .session_events(
                vec![SessionEvent::Position(150.5)],
                t0 + Duration::from_secs(70)
            )
            .should_flush_progress
    );

    // Explicit flush on non-drag scrub release consumes `Ready` without double-flushing later.
    let _ = ctrl.process_session_updates(
        vec![SessionEvent::Seek, SessionEvent::Position(155.0)],
        false,
        false,
        true,
        OnEof::Pause,
        t0 + Duration::from_secs(71),
    );
    ctrl.clear_ready_seek_progress_flush();
    assert!(
        !ctrl
            .session_events(
                vec![SessionEvent::Position(155.2)],
                t0 + Duration::from_secs(72)
            )
            .should_flush_progress
    );

    // 6. EOF uses sync save (`eof_outcome != None`), so `should_flush_progress` stays false
    //    even if `Paused(true)` arrives alongside `Ended(true)`.
    let eof = ctrl.session_events(
        vec![SessionEvent::Ended(true), SessionEvent::Paused(true)],
        t0 + Duration::from_secs(73),
    );
    assert_eq!(eof.eof_outcome, EofOutcome::SaveAndSettle);
    assert!(!eof.should_flush_progress);

    // 7. Pending media load or media switch resets any stale armed seek flush.
    let _ = ctrl.session_events(
        vec![SessionEvent::Ended(false), SessionEvent::Paused(false)],
        t0 + Duration::from_secs(74),
    );
    let _ = ctrl.process_session_updates(
        vec![SessionEvent::Seek],
        true,
        false,
        false,
        OnEof::Pause,
        t0 + Duration::from_secs(75),
    );
    // Mirror PlayerMachine::begin_load replacing the media before the app callback.
    ctrl.session_mut().state.reset_transport();
    ctrl.on_media_open_succeeded(PhotoDefault::Fit);
    assert!(
        !ctrl
            .session_events(
                vec![SessionEvent::Position(10.0)],
                t0 + Duration::from_secs(76)
            )
            .should_flush_progress
    );
}

#[test]
fn hold_right_speed_boost_disabled_and_non_playing_preserve_immediate_seek() {
    use super::SpeedBoostInputOutcome;

    let t0 = Instant::now();
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), t0);
    let right = || Some(HeldKey::bare("right"));

    // 1. Default (`hold_right_speed_boost = false`): every Right press (including OS repeats)
    //    dispatches immediate `SeekForward` with 0ms delay and never arms a hold timer.
    for _ in 0..4 {
        assert_eq!(
            ctrl.on_seek_forward_key_down(false, right()),
            SpeedBoostInputOutcome::SeekForward
        );
        assert!(!ctrl.has_pending_right_speed_boost());
        assert!(!ctrl.is_temporary_speed_boost_active());
    }

    // 2. When `seek_forward` is a modified chord (`hold_key = None`), enabling the setting
    //    does not hijack the modified shortcut.
    assert_eq!(
        ctrl.on_seek_forward_key_down(true, None),
        SpeedBoostInputOutcome::SeekForward
    );
    assert!(!ctrl.has_pending_right_speed_boost());

    // 3. When paused, live, photo, or unloaded, Right still seeks immediately instead of
    //    waiting 300ms for a boost that cannot engage.
    ctrl.session_mut().state.paused = true;
    assert_eq!(
        ctrl.on_seek_forward_key_down(true, right()),
        SpeedBoostInputOutcome::SeekForward
    );
    ctrl.session_mut().state.paused = false;

    ctrl.session_mut().state.is_live = true;
    assert_eq!(
        ctrl.on_seek_forward_key_down(true, right()),
        SpeedBoostInputOutcome::SeekForward
    );
    ctrl.session_mut().state.is_live = false;

    ctrl.session_mut().kind = Some(Kind::Photo);
    assert_eq!(
        ctrl.on_seek_forward_key_down(true, right()),
        SpeedBoostInputOutcome::SeekForward
    );
    ctrl.session_mut().kind = Some(Kind::Video);

    ctrl.session_mut().loaded = false;
    assert_eq!(
        ctrl.on_seek_forward_key_down(true, right()),
        SpeedBoostInputOutcome::SeekForward
    );
}

#[test]
fn hold_right_speed_boost_tap_seeks_on_release_and_hold_boosts_then_restores_across_interrupts() {
    use super::{
        HOLD_RIGHT_SPEED_BOOST_DELAY, SpeedBoostCancelReason, SpeedBoostInputOutcome,
        SpeedBoostTrigger,
    };
    use iris_core::ownership::ControlledStateKey;
    use iris_core::settings::HoldSpeedBoostRate;

    assert_eq!(HOLD_RIGHT_SPEED_BOOST_DELAY, Duration::from_millis(300));
    let assert_boost_res = |(out, err): (SpeedBoostInputOutcome, Option<anyhow::Error>),
                            expected: SpeedBoostInputOutcome| {
        assert!(err.is_none(), "unexpected boost error: {err:?}");
        assert_eq!(out, expected);
    };
    let t0 = Instant::now();
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), t0);
    ctrl.session_mut().state.speed = 1.25;
    let right = || Some(HeldKey::bare("right"));

    // 1. Short tap (< 300ms): KeyDown arms timer without seeking; OS repeats are ignored;
    //    KeyUp before timeout cancels timer and emits `SeekForward`; stale timer is ignored.
    let token_tap = ctrl.arm_seek_hold("right");
    assert!(ctrl.has_pending_right_speed_boost());
    assert!(!ctrl.is_temporary_speed_boost_active());
    assert!(ctrl.session().commands.is_empty());
    // OS key-repeats during pending window must neither re-arm nor trigger seek.
    assert_eq!(
        ctrl.on_seek_forward_key_down(true, right()),
        SpeedBoostInputOutcome::Ignored
    );
    // Unrelated key-up does not cancel pending right-arrow hold.
    assert_boost_res(
        ctrl.on_speed_boost_key_up("left"),
        SpeedBoostInputOutcome::Ignored,
    );
    assert!(ctrl.has_pending_right_speed_boost());
    // Release Right Arrow before 300ms -> normal seek_forward!
    assert_boost_res(
        ctrl.on_speed_boost_key_up("right"),
        SpeedBoostInputOutcome::SeekForward,
    );
    assert!(!ctrl.has_pending_right_speed_boost());
    // Stale timer callback for the already-released tap must be ignored.
    assert_boost_res(
        ctrl.on_hold_right_timeout(token_tap, HoldSpeedBoostRate::Three, true),
        SpeedBoostInputOutcome::Ignored,
    );
    assert_eq!(ctrl.session().state().speed, 1.25);

    // 2. Long hold (>= 300ms) across all configured rates (2x / 2.5x / 3x): engages boost,
    //    ignores OS repeats during hold/boost, preserves `effective_baseline_speed` & ownership,
    //    and restores exact pre-boost speed on release.
    for rate in HoldSpeedBoostRate::ALL {
        ctrl.session_mut().commands.clear();
        let token = ctrl.arm_seek_hold("right");
        assert_eq!(
            ctrl.on_seek_forward_key_down(true, right()),
            SpeedBoostInputOutcome::Ignored
        );
        assert_boost_res(
            ctrl.on_hold_right_timeout(token, rate, true),
            SpeedBoostInputOutcome::BoostEngaged { rate },
        );
        assert_eq!(ctrl.temporary_speed_boost_rate(), Some(rate));
        assert_eq!(
            ctrl.temporary_speed_boost_trigger(),
            Some(SpeedBoostTrigger::HoldRight)
        );
        assert_eq!(ctrl.session().state().speed, rate.multiplier());
        assert_eq!(ctrl.effective_baseline_speed(), 1.25);
        assert!(
            ctrl.ownership()
                .active_owner(ControlledStateKey::PlaybackSpeed)
                .is_none()
        );
        // OS key-repeats while boosting must be completely ignored.
        assert_eq!(
            ctrl.on_seek_forward_key_down(true, right()),
            SpeedBoostInputOutcome::Ignored
        );
        // KeyUp restores exact pre-boost speed without emitting a seek.
        assert_boost_res(
            ctrl.on_speed_boost_key_up("right"),
            SpeedBoostInputOutcome::BoostEnded,
        );
        assert!(!ctrl.is_temporary_speed_boost_active());
        assert_eq!(ctrl.session().state().speed, 1.25);
        assert_eq!(
            ctrl.session().commands,
            vec![
                format!("SetSpeed({:.2})", rate.multiplier()),
                "SetSpeed(1.25)".to_owned(),
            ]
        );
    }

    // 3. Window blur (`ResetToIdle`) restores pre-boost speed immediately and allows fresh press.
    let token = ctrl.arm_seek_hold("right");
    let _ = ctrl.on_hold_right_timeout(token, HoldSpeedBoostRate::Three, true);
    assert_eq!(ctrl.session().state().speed, 3.0);
    assert!(ctrl.cancel_temporary_speed_boost(SpeedBoostCancelReason::ResetToIdle));
    assert!(!ctrl.is_temporary_speed_boost_active());
    assert_eq!(ctrl.session().state().speed, 1.25);
    assert!(matches!(
        ctrl.on_seek_forward_key_down(true, right()),
        SpeedBoostInputOutcome::ArmRightHoldTimer { .. }
    ));
    let _ = ctrl.on_speed_boost_key_up("right");

    // 4. EOF, Pause, Media switch, and Modal (`SuppressUntilRelease`) restore pre-boost speed
    //    AND suppress subsequent OS repeats of the still-held key until KeyUp without phantom seek!
    let engage_right = |ctrl: &mut PlaybackOrchestrator<FakeSession>| {
        let tok = ctrl.arm_seek_hold("right");
        assert_boost_res(
            ctrl.on_hold_right_timeout(tok, HoldSpeedBoostRate::Three, true),
            SpeedBoostInputOutcome::BoostEngaged {
                rate: HoldSpeedBoostRate::Three,
            },
        );
    };

    // 4a. EOF restores speed and suppresses OS repeats until KeyUp.
    engage_right(&mut ctrl);
    let eof_rep = ctrl.session_events(vec![SessionEvent::Ended(true)], t0);
    assert!(eof_rep.changes.pause_or_speed_changed);
    assert!(!ctrl.is_temporary_speed_boost_active());
    assert_eq!(ctrl.session().state().speed, 1.25);
    assert_eq!(
        ctrl.on_seek_forward_key_down(true, right()),
        SpeedBoostInputOutcome::Ignored
    );
    assert_boost_res(
        ctrl.on_speed_boost_key_up("right"),
        SpeedBoostInputOutcome::Ignored,
    );
    ctrl.session_mut().state.ended = false;

    // 4b. Session Paused(true) restores speed and suppresses OS repeats until KeyUp.
    engage_right(&mut ctrl);
    let pause_rep = ctrl.session_events(vec![SessionEvent::Paused(true)], t0);
    assert!(pause_rep.changes.pause_or_speed_changed);
    assert!(!ctrl.is_temporary_speed_boost_active());
    assert_eq!(ctrl.session().state().speed, 1.25);
    assert_eq!(
        ctrl.on_seek_forward_key_down(true, right()),
        SpeedBoostInputOutcome::Ignored
    );
    let _ = ctrl.on_speed_boost_key_up("right");
    ctrl.session_mut().state.paused = false;

    // 4c. Media change (`begin_local_load`) restores speed and suppresses repeats until KeyUp.
    engage_right(&mut ctrl);
    let _ = ctrl.begin_local_load(Some(PathBuf::from("next_episode.mp4")));
    assert!(!ctrl.is_temporary_speed_boost_active());
    assert_eq!(ctrl.session().state().speed, 1.25);
    assert_eq!(
        ctrl.on_seek_forward_key_down(true, right()),
        SpeedBoostInputOutcome::Ignored
    );
    assert_boost_res(
        ctrl.on_speed_boost_key_up("right"),
        SpeedBoostInputOutcome::Ignored,
    );

    // 4d. Disabling setting mid-hold (`reconcile_temporary_speed_boost`) restores speed cleanly.
    engage_right(&mut ctrl);
    assert!(ctrl.reconcile_temporary_speed_boost(false, true, false));
    assert!(!ctrl.is_temporary_speed_boost_active());
    assert_eq!(ctrl.session().state().speed, 1.25);
}

#[test]
fn direct_hold_speed_boost_shortcut_engages_immediately_and_cooperates_with_speed_controls() {
    use super::{SpeedBoostCancelReason, SpeedBoostInputOutcome, SpeedBoostTrigger};
    use iris_core::ownership::AutomationOwner;
    use iris_core::settings::HoldSpeedBoostRate;

    let assert_boost_res = |(out, err): (SpeedBoostInputOutcome, Option<anyhow::Error>),
                            expected: SpeedBoostInputOutcome| {
        assert!(err.is_none(), "unexpected boost error: {err:?}");
        assert_eq!(out, expected);
    };
    let t0 = Instant::now();
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), t0);
    ctrl.session_mut().state.speed = 1.5;

    // 1. Direct `hold_speed_boost` key (`d`) engages at 0ms, ignores OS repeats,
    //    and restores exact pre-boost speed on release.
    let key_d = HeldKey::from_parts("d", false, false, false, false);
    assert_boost_res(
        ctrl.on_hold_speed_boost_key_down(key_d.clone(), HoldSpeedBoostRate::TwoPointFive),
        SpeedBoostInputOutcome::BoostEngaged {
            rate: HoldSpeedBoostRate::TwoPointFive,
        },
    );
    assert_eq!(
        ctrl.temporary_speed_boost_trigger(),
        Some(SpeedBoostTrigger::HoldShortcut)
    );
    assert_eq!(ctrl.session().state().speed, 2.5);
    assert_eq!(ctrl.effective_baseline_speed(), 1.5);
    // OS key-repeats must not re-snapshot pre-boost speed as 2.5x!
    assert_boost_res(
        ctrl.on_hold_speed_boost_key_down(key_d.clone(), HoldSpeedBoostRate::TwoPointFive),
        SpeedBoostInputOutcome::Ignored,
    );
    assert_eq!(ctrl.effective_baseline_speed(), 1.5);
    assert_boost_res(
        ctrl.on_speed_boost_key_up("d"),
        SpeedBoostInputOutcome::BoostEnded,
    );
    assert_eq!(ctrl.session().state().speed, 1.5);

    // 2. Modified binding (`shift-d`): releasing Shift modifier first ends boost via
    //    `on_speed_boost_modifiers_changed`, and blur (`ResetToIdle`) also restores cleanly.
    let shift_d = HeldKey::from_parts("d", true, false, false, false);
    assert_boost_res(
        ctrl.on_hold_speed_boost_key_down(shift_d.clone(), HoldSpeedBoostRate::Three),
        SpeedBoostInputOutcome::BoostEngaged {
            rate: HoldSpeedBoostRate::Three,
        },
    );
    assert_eq!(ctrl.session().state().speed, 3.0);
    // Holding Shift still keeps boost active.
    assert_boost_res(
        ctrl.on_speed_boost_modifiers_changed(true, false, false, false),
        SpeedBoostInputOutcome::Ignored,
    );
    assert!(ctrl.is_temporary_speed_boost_active());
    // Releasing Shift restores 1.5x immediately.
    assert_boost_res(
        ctrl.on_speed_boost_modifiers_changed(false, false, false, false),
        SpeedBoostInputOutcome::BoostEnded,
    );
    assert_eq!(ctrl.session().state().speed, 1.5);

    // Blur while holding `d` restores 1.5x cleanly.
    let _ = ctrl.on_hold_speed_boost_key_down(key_d.clone(), HoldSpeedBoostRate::Two);
    assert_eq!(ctrl.session().state().speed, 2.0);
    assert!(ctrl.cancel_temporary_speed_boost(SpeedBoostCancelReason::ResetToIdle));
    assert_eq!(ctrl.session().state().speed, 1.5);

    // 3. Ineligible states (paused, photo, live, unloaded) never engage boost; audio DOES engage.
    ctrl.session_mut().kind = Some(Kind::Audio);
    assert_boost_res(
        ctrl.on_hold_speed_boost_key_down(key_d.clone(), HoldSpeedBoostRate::Two),
        SpeedBoostInputOutcome::BoostEngaged {
            rate: HoldSpeedBoostRate::Two,
        },
    );
    let _ = ctrl.on_speed_boost_key_up("d");
    assert_eq!(ctrl.session().state().speed, 1.5);

    ctrl.session_mut().kind = Some(Kind::Photo);
    assert_boost_res(
        ctrl.on_hold_speed_boost_key_down(key_d.clone(), HoldSpeedBoostRate::Three),
        SpeedBoostInputOutcome::Ignored,
    );
    assert_boost_res(
        ctrl.on_speed_boost_key_up("d"),
        SpeedBoostInputOutcome::Ignored,
    );
    ctrl.session_mut().kind = Some(Kind::Video);
    ctrl.session_mut().state.paused = true;
    assert_boost_res(
        ctrl.on_hold_speed_boost_key_down(key_d.clone(), HoldSpeedBoostRate::Three),
        SpeedBoostInputOutcome::Ignored,
    );
    // Unpausing while `d` is still physically held from the paused press must not jump
    // into 3x on OS key-repeat until `d` is released and freshly pressed.
    ctrl.session_mut().state.paused = false;
    assert_boost_res(
        ctrl.on_hold_speed_boost_key_down(key_d.clone(), HoldSpeedBoostRate::Three),
        SpeedBoostInputOutcome::Ignored,
    );
    assert_boost_res(
        ctrl.on_speed_boost_key_up("d"),
        SpeedBoostInputOutcome::Ignored,
    );

    // 4. Pressing `]` (`step_speed_shortcut`) while holding temporary 3x boost steps from the
    //    1.50x pre-boost speed (`1.51x`), never from `3.00x`, and releasing `d` preserves `1.51x`!
    let _ = ctrl.on_hold_speed_boost_key_down(key_d.clone(), HoldSpeedBoostRate::Three);
    assert_eq!(ctrl.session().state().speed, 3.0);
    let stepped = ctrl.step_speed_shortcut(1, SpeedStep::Cents1, t0);
    assert!(stepped.error.is_none());
    assert!(!ctrl.is_temporary_speed_boost_active());
    assert!((ctrl.session().state().speed - 1.51).abs() < 1e-6);
    // Releasing the still-held boost key must NOT revert the user's explicit `1.51x`.
    assert_boost_res(
        ctrl.on_speed_boost_key_up("d"),
        SpeedBoostInputOutcome::Ignored,
    );
    assert!((ctrl.session().state().speed - 1.51).abs() < 1e-6);

    // 5. Explicit `set_speed` / `reset_speed` supersede active boost and win over release.
    let _ = ctrl.on_hold_speed_boost_key_down(key_d.clone(), HoldSpeedBoostRate::Three);
    assert_eq!(ctrl.session().state().speed, 3.0);
    assert!(ctrl.reset_speed().error.is_none());
    assert!(!ctrl.is_temporary_speed_boost_active());
    assert_eq!(ctrl.session().state().speed, 1.0);
    assert_boost_res(
        ctrl.on_speed_boost_key_up("d"),
        SpeedBoostInputOutcome::Ignored,
    );
    assert_eq!(ctrl.session().state().speed, 1.0);

    // 6. On a fresh media item (no manual speed takeover), temporary boost does NOT claim
    //    manual ownership, so automation `Command::SetSpeed` while boosting updates saved
    //    `pre_boost_speed` without breaking the held boost, and release restores `1.75x`.
    ctrl.on_media_open_succeeded(PhotoDefault::Fit);
    let _ = ctrl.on_hold_speed_boost_key_down(key_d.clone(), HoldSpeedBoostRate::Three);
    assert_eq!(ctrl.session().state().speed, 3.0);
    let (auto_out, _) = ctrl.request_automation_command(
        AutomationOwner::new("vendor.auto", "rule1"),
        Command::SetSpeed(1.75),
    );
    assert_eq!(auto_out, iris_core::ownership::AutomationOutcome::Deferred);
    assert!(ctrl.is_temporary_speed_boost_active());
    assert_eq!(ctrl.session().state().speed, 3.0);
    // Hold release must reveal the rule's speed, while persistence still sees the user's speed.
    assert_eq!(ctrl.effective_baseline_speed(), 1.0);
    assert_boost_res(
        ctrl.on_speed_boost_key_up("d"),
        SpeedBoostInputOutcome::BoostEnded,
    );
    assert_eq!(ctrl.session().state().speed, 1.75);

    // 7. Pressing `hold_speed_boost` while already boosting via `HoldRight` must not corrupt
    //    `pre_boost_speed`.
    let tok = ctrl.arm_seek_hold("right");
    let _ = ctrl.on_hold_right_timeout(tok, HoldSpeedBoostRate::Three, true);
    assert_eq!(ctrl.session().state().speed, 3.0);
    assert_boost_res(
        ctrl.on_hold_speed_boost_key_down(key_d.clone(), HoldSpeedBoostRate::Three),
        SpeedBoostInputOutcome::Ignored,
    );
    let _ = ctrl.on_speed_boost_key_up("right");
    assert_eq!(ctrl.session().state().speed, 1.75);

    // Disabling the rule during a hold must leave the hold intact and restore
    // the original speed on key-up, even after two intervening boosts.
    let _ = ctrl.on_hold_speed_boost_key_down(key_d, HoldSpeedBoostRate::Three);
    ctrl.release_automation_owner("vendor.auto");
    assert_eq!(ctrl.session().state().speed, 3.0);
    let _ = ctrl.on_speed_boost_key_up("d");
    assert_eq!(ctrl.session().state().speed, 1.0);
}

#[test]
fn speed_validation_precedes_arbitration_and_matches_the_reported_speed() {
    use iris_core::ownership::{AutomationOutcome, AutomationOwner, ControlledStateKey};
    use iris_core::settings::{MAX_SPEED, MIN_SPEED};
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), Instant::now());
    ctrl.set_locale(UiLocale::En);
    let key = ControlledStateKey::PlaybackSpeed;
    ctrl.request_automation_command(AutomationOwner::plugin("a"), Command::SetSpeed(1.75));
    ctrl.request_automation_command(AutomationOwner::plugin("b"), Command::SetSpeed(2.0));
    let id = ctrl.pending_automation_id(key).unwrap();
    for speed in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let (outcome, _) =
            ctrl.request_automation_command(AutomationOwner::plugin("c"), Command::SetSpeed(speed));
        assert_eq!(outcome, AutomationOutcome::Failed);
        let out = ctrl.set_speed(speed);
        assert!(out.error.is_some() && out.osd.is_none());
        assert!(ctrl.is_speed_owned_by_automation());
        assert_eq!(ctrl.pending_automation_id(key), Some(id));
    }
    assert_eq!(ctrl.session().commands, ["SetSpeed(1.75)"]);
    for (speed, expected) in [(99.0, MAX_SPEED), (-99.0, MIN_SPEED)] {
        let out = ctrl.set_speed(speed);
        assert_eq!(out.osd, Some(format!("Speed · {expected:.2}×")));
        assert_eq!(ctrl.session().state.speed, expected);
    }
}

#[test]
fn speed_override_is_restored_on_media_change_and_release_but_not_manual_takeover() {
    use iris_core::ownership::AutomationOwner;
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), Instant::now());
    ctrl.session_mut().state.speed = 1.25;
    let owner = AutomationOwner::new("plug", "rule");
    ctrl.session_mut().fail_next = Some(PlayerActionError::NotSeekable);
    let (outcome, failed) = ctrl.request_automation_command(owner.clone(), Command::SetSpeed(2.0));
    assert_eq!(outcome, iris_core::ownership::AutomationOutcome::Failed);
    assert!(failed.unwrap().error.is_some());
    assert!(!ctrl.is_speed_owned_by_automation());
    // The first failed request must not freeze a stale speed before the next observation.
    ctrl.session_mut().state.speed = 1.1;
    assert_eq!(ctrl.effective_baseline_speed(), 1.1);
    ctrl.session_mut().state.speed = 1.25;
    for speed in [1.5, 1.75] {
        assert!(
            ctrl.request_automation_command(owner.clone(), Command::SetSpeed(speed))
                .0
                .is_applied()
        );
    }
    assert_eq!(ctrl.effective_baseline_speed(), 1.25);
    ctrl.on_media_stopped();
    assert_eq!(ctrl.session().state().speed, 1.25);
    assert!(
        ctrl.request_automation_command(owner.clone(), Command::SetSpeed(1.75))
            .0
            .is_applied()
    );
    ctrl.on_media_open_succeeded(iris_core::settings::PhotoDefault::Fit);
    assert_eq!(ctrl.session().state().speed, 1.25);
    assert!(
        ctrl.request_automation_command(owner, Command::SetSpeed(1.5))
            .0
            .is_applied()
    );
    ctrl.set_speed(1.5);
    assert!(ctrl.release_automation_owner("plug").is_empty());
    assert_eq!(ctrl.effective_baseline_speed(), 1.5);
}

#[test]
fn reset_volume_restores_100_when_muted_quiet_or_boosted_and_emits_osd() {
    assert_eq!(BOOST_MAX_VOLUME, 200.0);
    let t0 = Instant::now();
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), t0);

    // 1. Boosted above 100% -> reset_volume restores 100% cleanly without losing boost ceiling.
    assert!(ctrl.set_volume_boost(true).error.is_none());
    assert_eq!(ctrl.session().state().max_volume, BOOST_MAX_VOLUME);
    assert!(ctrl.set_volume(175.0, t0).error.is_none());
    assert_eq!(ctrl.session().state().volume, 175.0);
    let from_boost = ctrl.reset_volume();
    assert!(from_boost.error.is_none());
    assert_eq!(from_boost.osd.as_deref(), Some("音量 · 100%"));
    assert_eq!(ctrl.session().state().volume, DEFAULT_MAX_VOLUME);
    assert!(!ctrl.session().state().muted);
    assert!(ctrl.deferred_osd.volume.is_none());

    // 2. Muted at low volume -> reset_volume both unmutes and restores 100%.
    assert!(ctrl.set_volume(25.0, t0).error.is_none());
    ctrl.session_mut().state.muted = true;
    ctrl.set_locale(UiLocale::En);
    let from_muted = ctrl.reset_volume();
    assert!(from_muted.error.is_none());
    assert_eq!(from_muted.osd.as_deref(), Some("Volume · 100%"));
    assert_eq!(ctrl.session().state().volume, DEFAULT_MAX_VOLUME);
    assert!(!ctrl.session().state().muted);

    // 3. Disabling volume boost clamps any >100% volume back to 100% and reports Off OSD.
    assert!(ctrl.set_volume(195.0, t0).error.is_none());
    assert_eq!(ctrl.session().state().volume, 195.0);
    let boost_off = ctrl.set_volume_boost(false);
    assert!(boost_off.error.is_none());
    assert_eq!(boost_off.osd.as_deref(), Some("Volume Boost · Off"));
    assert_eq!(ctrl.session().state().max_volume, DEFAULT_MAX_VOLUME);
    assert_eq!(ctrl.session().state().volume, DEFAULT_MAX_VOLUME);
}

#[test]
fn screenshot_title_excludes_session_only_stream_metadata() {
    for (url, expected) in [
        ("https://example.org/video.mp4?token=secret", None),
        ("https://example.org/video.mp4", Some("Episode")),
    ] {
        let session = FakeSession {
            uri: Some(url.into()),
            title: Some("Episode".into()),
            share_identity: MediaUri::parse(url).may_share_identity(),
            ..Default::default()
        };
        let ctrl = PlaybackOrchestrator::new(session, Instant::now());
        assert_eq!(ctrl.view().current_title(), Some("Episode"));
        assert_eq!(ctrl.view().screenshot_title(), expected);
    }
}

#[test]
fn system_media_controls_keep_private_titles_in_the_player() {
    let now = Instant::now();
    for shared in [true, false] {
        let mut ctrl = PlaybackOrchestrator::new(
            FakeSession {
                kind: Some(Kind::Audio),
                local_path: Some("private/song.flac".into()),
                share_identity: shared,
                ..Default::default()
            },
            now,
        );
        for private in [false, true, false] {
            ctrl.set_privacy_mode(private);
            for title in [None, Some("Song title")] {
                ctrl.session_mut().title = title.map(str::to_owned);
                let media = ctrl.poll_now_playing(true, now).unwrap().unwrap();
                assert!(!media.is_video);
                assert_eq!(ctrl.view().source_title(), title);
                assert_eq!(
                    media.title,
                    if private || !shared {
                        "Iris"
                    } else {
                        title.unwrap_or("song.flac")
                    }
                );
            }
        }
    }
}

#[test]
fn screenshot_completion_propagates_clipboard_flag_and_errors_via_command_reply() {
    let t0 = Instant::now();
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), t0);

    let path_copy = PathBuf::from("/tmp/Iris-copy.png");
    let path_disk = PathBuf::from("/tmp/Iris-disk.jpg");
    let path_fail = PathBuf::from("/tmp/Iris-fail.webp");

    let id_copy = ctrl.screenshot(path_copy.clone(), true, true).unwrap();
    let id_disk = ctrl.screenshot(path_disk.clone(), false, false).unwrap();
    let id_fail = ctrl.screenshot(path_fail.clone(), true, true).unwrap();

    // Synchronous failure does not record a pending clipboard entry.
    ctrl.session_mut().fail_next = Some(PlayerActionError::NoVisualMedia);
    assert!(
        ctrl.screenshot(PathBuf::from("/tmp/Iris-err.png"), false, true)
            .is_err()
    );
    assert_eq!(ctrl.pending_screenshot_clipboard.len(), 3);

    // Out-of-order mpv CommandReply events resolve each screenshot with its own clipboard flag.
    let report = ctrl.session_events(
        vec![
            SessionEvent::CommandReply {
                id: id_disk,
                error: 0,
            },
            SessionEvent::CommandReply {
                id: id_fail,
                error: -13,
            },
            SessionEvent::CommandReply {
                id: id_copy,
                error: 0,
            },
        ],
        t0 + Duration::from_millis(50),
    );
    assert_eq!(
        report.completed_screenshots,
        vec![
            CompletedScreenshot {
                id: id_disk,
                path: path_disk,
                copy_to_clipboard: false,
                error: None,
            },
            CompletedScreenshot {
                id: id_fail,
                path: path_fail,
                copy_to_clipboard: true,
                error: Some(-13),
            },
            CompletedScreenshot {
                id: id_copy,
                path: path_copy,
                copy_to_clipboard: true,
                error: None,
            },
        ]
    );
    assert!(ctrl.pending_screenshot_clipboard.is_empty());

    // Subsequent batch has no stale completions.
    let next = ctrl.session_events(Vec::new(), t0 + Duration::from_millis(100));
    assert!(next.completed_screenshots.is_empty());
}

#[test]
fn hold_right_speed_boost_works_on_secondary_seek_forward_key_d_alongside_right() {
    use super::{SpeedBoostInputOutcome, SpeedBoostTrigger};
    use iris_core::settings::HoldSpeedBoostRate;

    let t0 = Instant::now();
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), t0);
    ctrl.session_mut().state.speed = 1.25;

    // 1. Short tap on secondary `seek_forward` key `d` seeks on `d` key-up (ignoring unrelated `right` release).
    let tap_tok = ctrl.arm_seek_hold("d");
    assert_eq!(
        ctrl.pending_hold_right_key().map(|k| k.key.as_str()),
        Some("d")
    );
    assert_eq!(
        ctrl.on_speed_boost_key_up("right").0,
        SpeedBoostInputOutcome::Ignored
    );
    assert_eq!(
        ctrl.on_speed_boost_key_up("d").0,
        SpeedBoostInputOutcome::SeekForward
    );
    assert_eq!(
        ctrl.on_hold_right_timeout(tap_tok, HoldSpeedBoostRate::Three, true)
            .0,
        SpeedBoostInputOutcome::Ignored
    );

    // 2. Holding `d` >= 300ms engages boost and restores exact pre-boost speed on `d` release only.
    let hold_tok = ctrl.arm_seek_hold("d");
    assert_eq!(
        ctrl.on_hold_right_timeout(hold_tok, HoldSpeedBoostRate::TwoPointFive, true)
            .0,
        SpeedBoostInputOutcome::BoostEngaged {
            rate: HoldSpeedBoostRate::TwoPointFive
        }
    );
    assert_eq!(
        ctrl.temporary_speed_boost_trigger(),
        Some(SpeedBoostTrigger::HoldRight)
    );
    assert_eq!(ctrl.hold_right_key().map(|k| k.key.as_str()), Some("d"));
    assert_eq!(ctrl.session().state().speed, 2.5);
    // Releasing `right` while `d` is held must NOT prematurely end the `d` boost.
    assert_eq!(
        ctrl.on_speed_boost_key_up("right").0,
        SpeedBoostInputOutcome::Ignored
    );
    assert!(ctrl.is_temporary_speed_boost_active());
    // Releasing `d` restores exact pre-boost speed cleanly.
    assert_eq!(
        ctrl.on_speed_boost_key_up("d").0,
        SpeedBoostInputOutcome::BoostEnded
    );
    assert!(!ctrl.is_temporary_speed_boost_active());
    assert_eq!(ctrl.session().state().speed, 1.25);

    // 3. Immediately afterwards, holding `right` still works symmetrically!
    let right_tok = ctrl.arm_seek_hold("right");
    assert_eq!(
        ctrl.on_hold_right_timeout(right_tok, HoldSpeedBoostRate::Three, true)
            .0,
        SpeedBoostInputOutcome::BoostEngaged {
            rate: HoldSpeedBoostRate::Three
        }
    );
    assert_eq!(ctrl.session().state().speed, 3.0);
    assert_eq!(
        ctrl.on_speed_boost_key_up("d").0,
        SpeedBoostInputOutcome::Ignored
    );
    assert_eq!(
        ctrl.on_speed_boost_key_up("right").0,
        SpeedBoostInputOutcome::BoostEnded
    );
    assert_eq!(ctrl.session().state().speed, 1.25);

    // 4. Removing `d` from `seek_forward` mid-hold cancels active `d` boost cleanly via reconcile.
    let tok3 = ctrl.arm_seek_hold("d");
    let _ = ctrl.on_hold_right_timeout(tok3, HoldSpeedBoostRate::Two, true);
    assert_eq!(ctrl.session().state().speed, 2.0);
    assert!(ctrl.reconcile_temporary_speed_boost(true, false, true));
    assert!(!ctrl.is_temporary_speed_boost_active());
    assert_eq!(ctrl.session().state().speed, 1.25);
}

#[test]
fn failed_conflict_keeps_active_owner_and_restore_retries_without_reviving_the_grant() {
    use iris_core::ownership::{AutomationOwner, ControlledStateKey};
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), Instant::now());
    let key = ControlledStateKey::PlaybackSpeed;
    let a = AutomationOwner::new("one", "speed");
    let b = AutomationOwner::new("two", "speed");
    ctrl.session_mut().state.speed = 1.1;
    ctrl.request_automation_command(a.clone(), Command::SetSpeed(1.5));
    ctrl.request_automation_command(b.clone(), Command::SetSpeed(2.0));
    ctrl.session_mut().fail_next = Some(PlayerActionError::NotSeekable);
    assert!(
        ctrl.resolve_automation_conflict(key, ctrl.pending_automation_id(key).unwrap(), b.clone())
            .is_err()
    );
    assert_eq!(ctrl.ownership().active_owner(key), Some(&a));
    assert_eq!(ctrl.ownership().preferred_owner(key), None);
    assert_eq!(ctrl.session().state().speed, 1.5);
    ctrl.request_automation_command(b.clone(), Command::SetSpeed(2.0));
    let stale = ctrl.pending_automation_id(key).unwrap();
    ctrl.release_automation_owner("two");
    ctrl.resolve_automation_conflict(key, stale, b).unwrap();
    assert_eq!(ctrl.session().state().speed, 1.5);
    ctrl.session_mut().fail_next = Some(PlayerActionError::NotSeekable);
    ctrl.release_automation_owner("one");
    assert!(!ctrl.is_speed_owned_by_automation());
    assert_eq!(ctrl.effective_baseline_speed(), 1.1);
    ctrl.on_media_open_succeeded(iris_core::settings::PhotoDefault::Fit);
    assert_eq!(ctrl.session().state().speed, 1.1);
}

#[test]
fn rejected_explicit_speed_and_revoked_deferred_rule_restore_pre_hold_speed() {
    use iris_core::ownership::{AutomationOutcome, AutomationOwner};
    use iris_core::settings::HoldSpeedBoostRate;
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), Instant::now());
    ctrl.session_mut().state.speed = 1.1;
    let key = HeldKey::from_parts("d", true, false, false, false);
    ctrl.on_hold_speed_boost_key_down(key.clone(), HoldSpeedBoostRate::Three);
    ctrl.session_mut().fail_next = Some(PlayerActionError::NotSeekable);
    assert!(ctrl.step_speed_fine(1, SpeedStep::Cents1).error.is_some());
    assert!(ctrl.is_temporary_speed_boost_active());
    assert_eq!(ctrl.session().state().speed, 3.);
    assert_eq!(ctrl.effective_baseline_speed(), 1.1);
    let (outcome, _) =
        ctrl.request_automation_command(AutomationOwner::plugin("a"), Command::SetSpeed(1.8));
    assert_eq!(outcome, AutomationOutcome::Deferred);
    ctrl.release_automation_owner("a");
    assert!(
        ctrl.on_speed_boost_modifiers_changed(false, false, false, false)
            .1
            .is_none()
    );
    assert_eq!(ctrl.session().state().speed, 1.1);
    assert!(!ctrl.is_speed_owned_by_automation());
    ctrl.on_hold_speed_boost_key_down(key, HoldSpeedBoostRate::Three);
    ctrl.session_mut().fail_next = Some(PlayerActionError::NotSeekable);
    assert!(ctrl.on_speed_boost_key_up("d").1.is_some());
    assert_eq!(ctrl.effective_baseline_speed(), 1.1);
    ctrl.on_media_stopped();
    assert_eq!(ctrl.session().state().speed, 1.1);
}

#[test]
fn held_rule_switch_commits_at_submission_and_restores_the_prior_owner_on_error() {
    use iris_core::ownership::{AutomationOwner, ControlledStateKey};
    use iris_core::settings::HoldSpeedBoostRate;
    let key = ControlledStateKey::PlaybackSpeed;
    let a = AutomationOwner::plugin("a");
    let b = AutomationOwner::new("b", "study");
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), Instant::now());
    ctrl.session_mut().state.speed = 1.1;
    ctrl.request_automation_command(a.clone(), Command::SetSpeed(1.5));
    for fail in [true, false] {
        let hotkey = HeldKey::from_parts("d", false, false, false, false);
        ctrl.on_hold_speed_boost_key_down(hotkey, HoldSpeedBoostRate::Three);
        ctrl.request_automation_command(b.clone(), Command::SetSpeed(2.));
        let request = ctrl.pending_automation_id(key).unwrap();
        ctrl.resolve_automation_conflict(key, request, b.clone())
            .unwrap();
        assert_eq!(ctrl.ownership().active_owner(key), Some(&a));
        assert_eq!(ctrl.ownership().preferred_owner(key), None);
        assert_eq!(ctrl.session().state().speed, 3.);
        ctrl.record_user_ownership(ControlledStateKey::AspectRatio);
        if fail {
            ctrl.session_mut().fail_next = Some(PlayerActionError::NotSeekable);
        }
        let (_, error) = ctrl.on_speed_boost_key_up("d");
        assert_eq!(error.is_some(), fail);
        assert_eq!(
            ctrl.ownership().active_owner(key),
            Some(if fail { &a } else { &b })
        );
        assert_eq!(ctrl.ownership().preferred_owner(key), (!fail).then_some(&b));
        assert_eq!(ctrl.session().state().speed, if fail { 1.5 } else { 2. });
        assert!(
            ctrl.ownership()
                .is_manual_takeover(ControlledStateKey::AspectRatio)
        );
        assert_eq!(ctrl.effective_baseline_speed(), 1.1);
    }
}

#[test]
fn preferred_owner_invalidates_only_the_displaced_conflict_after_acceptance() {
    use iris_core::ownership::{AutomationOwner, ControlledStateKey};
    let mut c = PlaybackOrchestrator::new(FakeSession::default(), Instant::now());
    let key = ControlledStateKey::PlaybackSpeed;
    let a = AutomationOwner::plugin("a");
    let b = AutomationOwner::plugin("b");
    let x = AutomationOwner::plugin("preferred");
    c.request_automation_command(a.clone(), Command::SetSpeed(1.1));
    c.request_automation_command(x.clone(), Command::SetSpeed(1.2));
    c.resolve_automation_conflict(key, c.pending_automation_id(key).unwrap(), x.clone())
        .unwrap();
    c.on_media_stopped();
    c.request_automation_command(a, Command::SetSpeed(1.1));
    c.request_automation_command(b.clone(), Command::SetSpeed(1.3));
    let before = c.pending_automation_id(key).unwrap();
    c.session_mut().fail_next = Some(PlayerActionError::NotSeekable);
    c.request_automation_command(x.clone(), Command::SetSpeed(1.2));
    assert_eq!(c.pending_automation_id(key), Some(before));
    c.request_automation_command(x.clone(), Command::SetSpeed(1.2));
    assert_eq!(c.pending_automation_id(key), None);
    c.resolve_automation_conflict(key, before, b).unwrap();
    assert_eq!(c.ownership().active_owner(key), Some(&x));
    assert_eq!(c.session().state().speed, 1.2);
}

#[test]
fn concurrent_conflicts_are_isolated_and_superseded_callbacks_are_inert() {
    use iris_core::ownership::{AutomationOwner, ControlledStateKey};
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), Instant::now());
    let a = AutomationOwner::plugin("a");
    let b = AutomationOwner::plugin("b");
    let speed = ControlledStateKey::PlaybackSpeed;
    let sub = ControlledStateKey::SubtitleSelection;
    for owner in [&a, &b] {
        ctrl.request_automation_command(owner.clone(), Command::SetSpeed(1.5));
        ctrl.request_automation_command(owner.clone(), Command::ToggleSubtitles);
    }
    let old = ctrl.pending_automation_id(speed).unwrap();
    let other = ctrl.pending_automation_id(sub).unwrap();
    ctrl.request_automation_command(b.clone(), Command::SetSpeed(2.));
    let current = ctrl.pending_automation_id(speed).unwrap();
    assert_ne!(old, current);
    ctrl.resolve_automation_conflict(speed, old, b.clone())
        .unwrap();
    ctrl.cancel_automation_conflict(speed, old);
    ctrl.resolve_automation_conflict(sub, current, b.clone())
        .unwrap();
    assert_eq!(ctrl.pending_automation_id(speed), Some(current));
    assert_eq!(ctrl.pending_automation_id(sub), Some(other));
    ctrl.resolve_automation_conflict(speed, current, b.clone())
        .unwrap();
    assert_eq!(ctrl.session().state().speed, 2.);
    assert_eq!(ctrl.ownership().active_owner(sub), Some(&a));
    ctrl.resolve_automation_conflict(sub, other, b.clone())
        .unwrap();
    for key in [speed, sub] {
        assert_eq!(ctrl.ownership().preferred_owner(key), Some(&b));
        assert_eq!(ctrl.pending_automation_id(key), None);
    }
}

#[test]
fn audio_channel_expansion_passthrough_downmix_and_gain_actions_emit_commands_and_osd() {
    use iris_core::settings::AudioPassthroughMode;

    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), Instant::now());
    ctrl.set_locale(UiLocale::En);

    let out_51 = ctrl.set_audio_channels(AudioChannelsMode::Surround51);
    assert!(out_51.error.is_none());
    assert_eq!(out_51.osd.as_deref(), Some("Channels · 5.1"));

    let out_71 = ctrl.set_audio_channels(AudioChannelsMode::Surround71);
    assert!(out_71.error.is_none());
    assert_eq!(out_71.osd.as_deref(), Some("Channels · 7.1"));

    let out_pt = ctrl.set_audio_passthrough(AudioPassthroughMode::Ac3Dts);
    assert!(out_pt.error.is_none());
    assert_eq!(out_pt.osd.as_deref(), Some("Passthrough · AC-3 / DTS"));

    let out_norm = ctrl.set_audio_normalize_downmix(true);
    assert!(out_norm.error.is_none());
    assert_eq!(out_norm.osd.as_deref(), Some("Normalize Downmix · On"));

    let out_swr = ctrl.set_audio_downmix_levels(2.5, -1.5, true, Some("Center · +2.5 dB".into()));
    assert!(out_swr.error.is_none());
    assert_eq!(out_swr.osd.as_deref(), Some("Center · +2.5 dB"));

    let out_gain = ctrl.set_audio_gain_db(3.0);
    assert!(out_gain.error.is_none());
    assert_eq!(out_gain.osd.as_deref(), Some("Audio Gain · +3.0 dB"));

    let out_gain_zero = ctrl.set_audio_gain_db(f64::NAN);
    assert!(out_gain_zero.error.is_none());
    assert_eq!(out_gain_zero.osd.as_deref(), Some("Audio Gain · 0.0 dB"));

    assert_eq!(
        ctrl.session().commands,
        vec![
            "SetAudioChannels(Surround51)",
            "SetAudioChannels(Surround71)",
            "SetAudioPassthrough(Ac3Dts)",
            "SetAudioNormalizeDownmix(true)",
            "SetAudioDownmixLevels(2.5,-1.5,true)",
            "SetAudioGainDb(3.0)",
            "SetAudioGainDb(0.0)",
        ]
    );
}

#[test]
fn cache_end_report_uses_absolute_demuxer_endpoint_without_position_jitter() {
    let t0 = Instant::now();
    let mut sess = FakeSession {
        local_path: Some(PathBuf::from("/tmp/movie.mkv")),
        ..Default::default()
    };
    sess.state.duration = 120.0;
    let mut ctrl = PlaybackOrchestrator::new(sess, t0);

    let r0 = ctrl.session_events(
        vec![
            SessionEvent::Position(10.0),
            SessionEvent::CacheEnd(Some(30.0)),
        ],
        t0,
    );
    assert!(r0.cache_duration_changed);
    assert_eq!(r0.cache_end, Some(30.0));

    // Subsequent `Position` ticks without a new `CacheEnd` must keep `cache_end`
    // pinned at 30.0 rather than oscillating via `time_pos + cache_duration`.
    for pos in [10.1, 10.5, 11.2, 15.0] {
        let r = ctrl.session_events(
            vec![SessionEvent::Position(pos)],
            t0 + Duration::from_millis((pos * 100.0) as u64),
        );
        assert!(!r.cache_duration_changed);
        assert_eq!(r.cache_end, Some(30.0));
    }

    // `CacheEnd(None)` and `CacheEnd(Some(0.0))` clear the buffered bar cleanly.
    let cleared = ctrl.session_events(
        vec![SessionEvent::CacheEnd(None)],
        t0 + Duration::from_secs(2),
    );
    assert!(cleared.cache_duration_changed);
    assert_eq!(cleared.cache_end, None);

    let zeroed = ctrl.session_events(
        vec![SessionEvent::CacheEnd(Some(0.0))],
        t0 + Duration::from_secs(3),
    );
    assert!(zeroed.cache_duration_changed);
    assert_eq!(zeroed.cache_end, None);

    // Live streams suppress `cache_end` even when mpv reports `demuxer-cache-time`.
    ctrl.session_mut().state.is_live = true;
    let live = ctrl.session_events(
        vec![SessionEvent::CacheEnd(Some(45.0))],
        t0 + Duration::from_secs(4),
    );
    assert!(live.cache_duration_changed);
    assert_eq!(live.cache_end, None);
}

#[test]
fn stop_to_idle_restores_active_speed_boost_before_stop_and_clears_transient_state() {
    use super::SpeedBoostInputOutcome;
    use iris_core::settings::HoldSpeedBoostRate;

    let t0 = Instant::now();
    let mut ctrl = PlaybackOrchestrator::new(FakeSession::default(), t0);
    ctrl.session_mut().state.speed = 1.25;
    let bumped = ctrl.bump_subtitle_track_revision(1);
    assert!(bumped > 1);

    let key_d = HeldKey::from_parts("d", false, false, false, false);
    let (engaged, err) = ctrl.on_hold_speed_boost_key_down(key_d.clone(), HoldSpeedBoostRate::Two);
    assert!(err.is_none());
    assert_eq!(
        engaged,
        SpeedBoostInputOutcome::BoostEngaged {
            rate: HoldSpeedBoostRate::Two,
        }
    );
    assert!(ctrl.is_temporary_speed_boost_active());
    assert_eq!(ctrl.session().state().speed, 2.0);
    ctrl.session_mut().commands.clear();

    ctrl.stop_to_idle().expect("stop_to_idle must succeed");
    assert!(!ctrl.is_temporary_speed_boost_active());
    assert_eq!(ctrl.session().state().speed, 1.25);
    assert_eq!(
        ctrl.session().commands,
        vec!["SetSpeed(1.25)".to_owned(), "Stop".to_owned()],
        "pre-boost speed must be restored on the session before Stop"
    );
    assert_eq!(
        ctrl.subtitle_track_revision(1),
        1,
        "stop_to_idle must clear subtitle_track_revisions like on_media_stopped"
    );

    // Because `stop_to_idle` cancelled the boost with `SuppressUntilRelease`, OS key-repeats
    // while `d` remains physically held must be suppressed even if new media becomes loaded.
    ctrl.session_mut().loaded = true;
    let (repeat, err) = ctrl.on_hold_speed_boost_key_down(key_d.clone(), HoldSpeedBoostRate::Two);
    assert!(err.is_none());
    assert_eq!(repeat, SpeedBoostInputOutcome::Ignored);
    assert!(!ctrl.is_temporary_speed_boost_active());

    // Releasing `d` clears suppression so the next fresh press engages normally.
    let (released, err) = ctrl.on_speed_boost_key_up("d");
    assert!(err.is_none());
    assert_eq!(released, SpeedBoostInputOutcome::Ignored);
    let (fresh, err) = ctrl.on_hold_speed_boost_key_down(key_d, HoldSpeedBoostRate::Two);
    assert!(err.is_none());
    assert_eq!(
        fresh,
        SpeedBoostInputOutcome::BoostEngaged {
            rate: HoldSpeedBoostRate::Two,
        }
    );
}
