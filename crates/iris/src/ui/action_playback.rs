//! Playback, seek, volume, speed, track, chapter, and queue-step GPUI action
//! adapters delegating all orchestration to [`iris_app::AppModel`].

use std::path::PathBuf;
use std::time::Instant;

use gpui::{Context, Keystroke, Modifiers, PathPromptOptions, Window};
use iris_app::{
    HOLD_RIGHT_SPEED_BOOST_DELAY, PendingSubtitle, PlaybackActionOutcome, SpeedBoostCancelReason,
    SpeedBoostInputOutcome,
};
use iris_core::keymap::{self, HeldKey, Keymap};
use iris_core::library::{self, Kind};
use iris_core::player::SubtitleSlot;
use iris_core::settings::OnEof;

use super::WindowShell;
use super::actions::{
    AudioDelayBack, AudioDelayForward, AudioDelayReset, ClearAbLoop, CycleAbLoop, CycleAudio,
    CyclePlaybackMode, CycleSub, FrameBack, FrameForward, HoldSpeedBoost, LoadSubtitle,
    NextChapter, OpenNextMedia, OpenPreviousMedia, PrevChapter, ResetSpeed, SeekBackwardExact,
    SeekBackwardLarge, SeekForwardExact, SeekForwardLarge, SpeedDown, SpeedUp, SubDelayBack,
    SubDelayForward, SubDelayReset, SubSeekNext, SubSeekPrev, ToggleLoop, ToggleMute, TogglePause,
    ToggleSubs, VolumeDown, VolumeUp,
};
use super::window_manager::WindowManager;

fn hold_seek_keys(map: &Keymap, scope: u8) -> Vec<String> {
    map.effective_keys_in_scope("seek_forward", scope)
        .iter()
        .filter_map(|spec| keymap::unmodified_single_key(spec))
        .collect()
}

impl WindowShell {
    pub(in crate::ui) fn apply_playback_action(
        &mut self,
        outcome: PlaybackActionOutcome,
        cx: &mut Context<Self>,
    ) {
        self.apply_playback_action_inner(outcome, true, cx);
    }

    pub(in crate::ui) fn apply_playback_action_silent(
        &mut self,
        outcome: PlaybackActionOutcome,
        cx: &mut Context<Self>,
    ) {
        self.apply_playback_action_inner(outcome, false, cx);
    }

    pub(in crate::ui) fn apply_remembered_playback_action(
        &mut self,
        outcome: PlaybackActionOutcome,
        wb: iris_app::WorkbenchDomainChanges,
        cx: &mut Context<Self>,
    ) {
        self.apply_playback_action(outcome, cx);
        self.apply_workbench_changes(wb, None, cx);
    }

    pub(in crate::ui) fn apply_remembered_playback_action_silent(
        &mut self,
        outcome: PlaybackActionOutcome,
        wb: iris_app::WorkbenchDomainChanges,
        cx: &mut Context<Self>,
    ) {
        self.apply_playback_action_silent(outcome, cx);
        self.apply_workbench_changes(wb, None, cx);
    }

    fn apply_playback_action_inner(
        &mut self,
        outcome: PlaybackActionOutcome,
        show_osd: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(error) = outcome.error {
            log::warn!("player command failed: {error:#}");
            let loc = self.ui_locale();
            self.show_error_toast(super::strings::errors::player_action_error(loc, &error), cx);
            return;
        }
        if outcome.claimed_playback {
            WindowManager::defer_claim_active_playback(self.window_id, cx);
        }
        if outcome.reset_image_view {
            self.app.playback_mut().take_pending_photo_actual();
            // A successful rotation changes the display axes. Restart a
            // width-fitted photo at the top of its new oriented bounds.
            let width_view = if self.active().image.fits_width() {
                self.photo_view_at_width()
            } else {
                None
            };
            self.active_mut().image = width_view.unwrap_or_default();
            self.apply_image_view(cx);
        } else if let Some(axis) = outcome.flip_pan_axis {
            self.active_mut().image.flip_pan(axis);
            self.apply_image_view(cx);
        }
        if show_osd && let Some(osd) = outcome.osd {
            self.show_osd(osd, cx);
        }
    }

    pub(super) fn cycle_ab_loop(
        &mut self,
        _: &CycleAbLoop,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.playback_mut().cycle_ab_loop();
        self.apply_playback_action(out, cx);
    }

    pub(super) fn clear_ab_loop(
        &mut self,
        _: &ClearAbLoop,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.playback_mut().clear_ab_loop();
        self.apply_playback_action(out, cx);
    }

    pub(super) fn toggle_pause(&mut self, _: &TogglePause, _: &mut Window, cx: &mut Context<Self>) {
        // Explicit pause/play supersedes any pending 200ms single-click viewport debounce.
        self.chrome.scrub.click_seq = self.chrome.scrub.click_seq.wrapping_add(1);
        #[cfg(any(debug_assertions, feature = "devtools"))]
        {
            self.pause_dispatches += 1;
        }
        if self.document_viewer.is_open() {
            self.toggle_document_playback(cx);
            return;
        }
        if self.photo_animated() {
            self.toggle_photo_animation(cx);
            return;
        }
        let out = self.app.playback_mut().toggle_pause();
        self.apply_playback_action(out, cx);
    }

    pub(super) fn seek_back(
        &mut self,
        _: &SeekBackwardExact,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.seek_relative_step(false);
        self.apply_playback_action(out, cx);
    }

    pub(super) fn seek_forward_immediate(&mut self, cx: &mut Context<Self>) {
        let out = self.app.seek_relative_step(true);
        self.apply_playback_action(out, cx);
    }

    pub(super) fn hold_seek_key_label(&self) -> String {
        let scope = match self.shortcut_scope() {
            keymap::SCOPE_AUDIO => keymap::SCOPE_AUDIO,
            _ => keymap::SCOPE_VIDEO,
        };
        hold_seek_keys(&self.live_keymap(), scope)
            .into_iter()
            .map(|key| keymap::format_keystroke_display(&key, crate::platform::IS_MACOS))
            .collect::<Vec<_>>()
            .join(" / ")
    }

    fn seek_forward_allows_hold_key(&self, key: &HeldKey) -> bool {
        !key.has_modifiers()
            && hold_seek_keys(&self.live_keymap(), self.shortcut_scope())
                .iter()
                .any(|bare| bare.eq_ignore_ascii_case(&key.key))
    }

    pub(super) fn seek_forward(
        &mut self,
        action: &SeekForwardExact,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let hold_right_enabled = self.settings().hold_right_speed_boost;
        let hold_key = if action.key.is_empty() {
            iris_core::keymap::unmodified_single_key(
                &self
                    .live_keymap()
                    .effective_key_in_scope("seek_forward", self.shortcut_scope()),
            )
        } else {
            iris_core::keymap::unmodified_single_key(&action.key)
        }
        .map(HeldKey::bare);
        match self
            .app
            .playback_mut()
            .on_seek_forward_key_down(hold_right_enabled, hold_key)
        {
            SpeedBoostInputOutcome::SeekForward => self.seek_forward_immediate(cx),
            SpeedBoostInputOutcome::ArmRightHoldTimer { token } => {
                cx.spawn_in(window, async move |this, cx| {
                    cx.background_executor()
                        .timer(HOLD_RIGHT_SPEED_BOOST_DELAY)
                        .await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.on_hold_right_speed_boost_timeout(token, window, cx);
                    });
                })
                .detach();
            }
            SpeedBoostInputOutcome::Ignored
            | SpeedBoostInputOutcome::BoostEngaged { .. }
            | SpeedBoostInputOutcome::BoostEnded => {}
        }
    }

    fn apply_speed_boost_outcome(
        &mut self,
        outcome: SpeedBoostInputOutcome,
        error: Option<anyhow::Error>,
        cx: &mut Context<Self>,
    ) {
        if let Some(error) = error {
            log::warn!("temporary speed boost command failed: {error:#}");
            let loc = self.ui_locale();
            self.show_error_toast(super::strings::errors::player_action_error(loc, &error), cx);
        }
        match outcome {
            SpeedBoostInputOutcome::Ignored => {}
            SpeedBoostInputOutcome::SeekForward => self.seek_forward_immediate(cx),
            SpeedBoostInputOutcome::ArmRightHoldTimer { .. } => {}
            SpeedBoostInputOutcome::BoostEngaged { .. } => {
                self.chrome.feedback.clear_osd();
                self.notify_ui(cx);
            }
            SpeedBoostInputOutcome::BoostEnded => {
                self.notify_ui(cx);
            }
        }
    }

    fn on_hold_right_speed_boost_timeout(
        &mut self,
        token: u64,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let key_still_bound = self
            .app
            .playback()
            .pending_hold_right_key()
            .is_some_and(|key| self.seek_forward_allows_hold_key(key));
        let ui_allows_boost = window.is_window_active()
            && !self.has_blocking_overlay()
            && !self.text_inputs.is_any_focused(window)
            && !self.gallery_open()
            && self.settings().hold_right_speed_boost
            && key_still_bound;
        let rate = self.settings().hold_speed_boost_rate;
        let (outcome, err) =
            self.app
                .playback_mut()
                .on_hold_right_timeout(token, rate, ui_allows_boost);
        self.apply_speed_boost_outcome(outcome, err, cx);
    }

    pub(super) fn hold_speed_boost(
        &mut self,
        action: &HoldSpeedBoost,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !window.is_window_active()
            || self.has_blocking_overlay()
            || self.text_inputs.is_any_focused(window)
            || self.gallery_open()
        {
            return;
        }
        let os = cx.platform_info().os;
        let spec = if action.key.is_empty() {
            self.live_keymap()
                .effective_key_in_scope("hold_speed_boost", self.shortcut_scope())
        } else {
            action.key.clone()
        };
        let Some(binding) = iris_core::keymap::gpui_binding(&spec)
            .and_then(|spec| Keystroke::parse_with_os(&spec, os).ok())
        else {
            return;
        };
        let key = super::held_key(binding);
        let rate = self.settings().hold_speed_boost_rate;
        let (outcome, err) = self
            .app
            .playback_mut()
            .on_hold_speed_boost_key_down(key, rate);
        self.apply_speed_boost_outcome(outcome, err, cx);
    }

    pub(super) fn handle_speed_boost_key_up(&mut self, released_key: &str, cx: &mut Context<Self>) {
        let (outcome, err) = self.app.playback_mut().on_speed_boost_key_up(released_key);
        self.apply_speed_boost_outcome(outcome, err, cx);
    }

    pub(super) fn handle_speed_boost_modifiers_changed(
        &mut self,
        mods: Modifiers,
        cx: &mut Context<Self>,
    ) {
        let (outcome, err) = self.app.playback_mut().on_speed_boost_modifiers_changed(
            mods.shift,
            mods.control,
            mods.alt,
            mods.platform,
        );
        self.apply_speed_boost_outcome(outcome, err, cx);
    }

    pub(super) fn cancel_temporary_speed_boost(
        &mut self,
        reason: SpeedBoostCancelReason,
        cx: &mut Context<Self>,
    ) {
        if self.app.playback_mut().cancel_temporary_speed_boost(reason) {
            self.notify_ui(cx);
        }
    }

    pub(super) fn reconcile_temporary_speed_boost(
        &mut self,
        keymap_changed: bool,
        cx: &mut Context<Self>,
    ) {
        if keymap_changed {
            self.end_speed_ramp();
            self.end_photo_peek(None, cx);
        }
        let hold_right_enabled = self.settings().hold_right_speed_boost;
        let seek_forward_allows_hold = self
            .app
            .playback()
            .hold_right_key()
            .is_some_and(|key| self.seek_forward_allows_hold_key(key));
        if self.app.playback_mut().reconcile_temporary_speed_boost(
            hold_right_enabled,
            seek_forward_allows_hold,
            keymap_changed,
        ) {
            self.notify_ui(cx);
        }
    }

    pub(super) fn seek_back_large(
        &mut self,
        _: &SeekBackwardLarge,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.seek_relative_large(false);
        self.apply_playback_action(out, cx);
    }

    pub(super) fn seek_forward_large(
        &mut self,
        _: &SeekForwardLarge,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.seek_relative_large(true);
        self.apply_playback_action(out, cx);
    }

    pub(super) fn frame_back(&mut self, _: &FrameBack, _: &mut Window, cx: &mut Context<Self>) {
        self.chrome.scrub.click_seq = self.chrome.scrub.click_seq.wrapping_add(1);
        let out = self.app.frame_step(false);
        self.apply_playback_action(out, cx);
    }

    pub(super) fn frame_forward(
        &mut self,
        _: &FrameForward,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.chrome.scrub.click_seq = self.chrome.scrub.click_seq.wrapping_add(1);
        let out = self.app.frame_step(true);
        self.apply_playback_action(out, cx);
    }

    pub(super) fn volume_up(&mut self, _: &VolumeUp, _: &mut Window, cx: &mut Context<Self>) {
        self.adjust_volume_by(5., cx);
    }

    pub(super) fn volume_down(&mut self, _: &VolumeDown, _: &mut Window, cx: &mut Context<Self>) {
        self.adjust_volume_by(-5., cx);
    }

    pub(super) fn adjust_volume_by(&mut self, delta: f64, cx: &mut Context<Self>) {
        let at_default_ceiling = delta > 0.0
            && !self.settings().volume_boost
            && !self.playback_view().state().muted
            && self.playback_view().state().volume >= iris_core::settings::DEFAULT_MAX_VOLUME - 0.5;
        match self.app.adjust_volume_by(delta, Instant::now()) {
            Err(error) => {
                let prefix = self.ui_locale().pick("操作失败", "Action failed");
                self.show_toast(format!("{prefix} · {error}"), cx);
            }
            Ok(wb) => {
                self.apply_workbench_changes(wb, None, cx);
                if at_default_ceiling {
                    let loc = self.ui_locale();
                    self.show_osd(
                        loc.pick(
                            "音量 · 100%（音频菜单可开启 200% 增益）",
                            "Volume · 100% (enable 200% boost in Audio menu)",
                        ),
                        cx,
                    );
                }
            }
        }
    }

    pub(in crate::ui) fn set_user_volume(&mut self, volume: f64, cx: &mut Context<Self>) {
        let (out, changes) = self.app.set_volume(volume, Instant::now());
        self.apply_remembered_playback_action(out, changes, cx);
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn reset_volume(&mut self, cx: &mut Context<Self>) {
        self.chrome.scrub.dragging_volume = false;
        let (out, wb) = self.app.reset_volume();
        self.apply_remembered_playback_action(out, wb, cx);
        self.notify_ui(cx);
    }

    pub(super) fn toggle_mute(&mut self, _: &ToggleMute, _: &mut Window, cx: &mut Context<Self>) {
        let (out, wb) = self.app.toggle_mute();
        self.apply_remembered_playback_action(out, wb, cx);
    }

    pub(super) fn speed_down(&mut self, _: &SpeedDown, _: &mut Window, cx: &mut Context<Self>) {
        let (out, wb) = self.app.step_speed_shortcut(-1, Instant::now());
        self.apply_remembered_playback_action(out, wb, cx);
    }

    pub(super) fn speed_up(&mut self, _: &SpeedUp, _: &mut Window, cx: &mut Context<Self>) {
        let (out, wb) = self.app.step_speed_shortcut(1, Instant::now());
        self.apply_remembered_playback_action(out, wb, cx);
    }

    pub(super) fn step_speed_fine(&mut self, direction: isize, cx: &mut Context<Self>) {
        let (out, wb) = self.app.step_speed_fine(direction);
        self.apply_remembered_playback_action(out, wb, cx);
    }

    pub(super) fn reset_speed(&mut self, _: &ResetSpeed, _: &mut Window, cx: &mut Context<Self>) {
        let (out, wb) = self.app.reset_speed();
        self.apply_remembered_playback_action(out, wb, cx);
    }

    fn finish_playback_mode_change(
        &mut self,
        mode: OnEof,
        wb: iris_app::WorkbenchDomainChanges,
        queue_changed: bool,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        let osd = if self.app.is_queue_active_for_current() && mode == OnEof::Pause {
            loc.pick(
                "播放模式 · 本曲播完后暂停",
                "Playback Mode · Pause After Current",
            )
            .to_owned()
        } else {
            format!(
                "{} · {}",
                loc.pick("播放模式", "Playback Mode"),
                super::strings::settings::media::on_eof_label(loc, mode),
            )
        };
        self.show_osd(osd, cx);
        if queue_changed {
            self.broadcast_queue_changed_now(window.as_deref_mut(), cx);
        }
        self.apply_workbench_changes(wb, window.as_deref_mut(), cx);
        let state_out = self.app.broadcast_plugin_state_changed(Instant::now());
        self.apply_plugin_outcome(state_out, window, cx);
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn apply_playback_mode_selection(
        &mut self,
        mode: OnEof,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if self.playback_view().state().is_live {
            return;
        }
        let (wb, queue_changed) = self.app.set_playback_mode(mode);
        self.finish_playback_mode_change(mode, wb, queue_changed, window, cx);
    }

    pub(super) fn toggle_loop(
        &mut self,
        _: &ToggleLoop,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = self.playback_view();
        if !view.is_loaded() || view.state().is_live {
            return;
        }
        let (mode, wb, queue_changed) = self.app.toggle_single_loop();
        self.finish_playback_mode_change(mode, wb, queue_changed, Some(window), cx);
    }

    pub(super) fn cycle_playback_mode(
        &mut self,
        _: &CyclePlaybackMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.playback_view().state().is_live {
            return;
        }
        let (mode, wb, queue_changed) = self.app.cycle_playback_mode();
        self.finish_playback_mode_change(mode, wb, queue_changed, Some(window), cx);
    }

    pub(super) fn toggle_subs(&mut self, _: &ToggleSubs, _: &mut Window, cx: &mut Context<Self>) {
        let (out, wb) = self.app.toggle_subtitles();
        self.apply_remembered_playback_action(out, wb, cx);
    }

    pub(super) fn cycle_sub(&mut self, _: &CycleSub, _: &mut Window, cx: &mut Context<Self>) {
        let (out, wb) = self.app.cycle_subtitle_track();
        self.apply_remembered_playback_action(out, wb, cx);
    }

    pub(super) fn sub_seek_prev(
        &mut self,
        _: &SubSeekPrev,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.seek_subtitle_cue(false);
        self.apply_playback_action(out, cx);
    }

    pub(super) fn sub_seek_next(
        &mut self,
        _: &SubSeekNext,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.seek_subtitle_cue(true);
        self.apply_playback_action(out, cx);
    }

    pub(super) fn sub_delay_back(
        &mut self,
        _: &SubDelayBack,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.playback_mut().adjust_sub_delay(-0.1);
        self.apply_playback_action(out, cx);
    }

    pub(super) fn sub_delay_forward(
        &mut self,
        _: &SubDelayForward,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.playback_mut().adjust_sub_delay(0.1);
        self.apply_playback_action(out, cx);
    }

    pub(super) fn sub_delay_reset(
        &mut self,
        _: &SubDelayReset,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.playback_mut().reset_sub_delay();
        self.apply_playback_action(out, cx);
    }

    pub(super) fn cycle_audio(&mut self, _: &CycleAudio, _: &mut Window, cx: &mut Context<Self>) {
        let out = self.app.playback_mut().cycle_audio_track();
        self.apply_playback_action(out, cx);
    }

    pub(super) fn audio_delay_back(
        &mut self,
        _: &AudioDelayBack,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.playback_mut().adjust_audio_delay(-0.05);
        self.apply_playback_action(out, cx);
    }

    pub(super) fn audio_delay_forward(
        &mut self,
        _: &AudioDelayForward,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.playback_mut().adjust_audio_delay(0.05);
        self.apply_playback_action(out, cx);
    }

    pub(super) fn audio_delay_reset(
        &mut self,
        _: &AudioDelayReset,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.playback_mut().reset_audio_delay();
        self.apply_playback_action(out, cx);
    }

    pub(super) fn load_subtitle(
        &mut self,
        _: &LoadSubtitle,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prompt_load_subtitles(SubtitleSlot::Primary, cx);
    }

    /// Loads at most the first subtitle file into `slot`, scrubbing OS recent-documents
    /// lists in Privacy Mode, and reports how many extra files were ignored.
    pub(in crate::ui) fn load_subtitles_in_slot(
        &mut self,
        paths: Vec<PathBuf>,
        slot: SubtitleSlot,
        cx: &mut Context<Self>,
    ) {
        let mut subs = paths.into_iter().filter(|p| library::is_subtitle(p));
        let Some(first) = subs.next() else {
            return;
        };
        if self.settings().privacy_mode {
            crate::platform::clear_os_recent_documents();
        }
        let ignored = subs.count();
        let pending = self.media_load_pending();
        if self
            .app
            .playback_mut()
            .enqueue_subtitles(vec![PendingSubtitle { path: first, slot }], pending)
        {
            self.flush_pending_subtitles_with_ignored(ignored, cx);
        } else if ignored > 0 {
            let loc = self.ui_locale();
            let msg = match loc {
                iris_core::locale::UiLocale::ZhHans => {
                    format!("已排队 1 个字幕文件（忽略其余 {ignored} 个）")
                }
                iris_core::locale::UiLocale::En => {
                    format!("Queued 1 subtitle file (ignored {ignored} extra)")
                }
            };
            self.show_toast(msg, cx);
        }
    }

    pub(in crate::ui) fn prompt_load_subtitles(
        &mut self,
        slot: SubtitleSlot,
        cx: &mut Context<Self>,
    ) {
        if self.has_active_modal() {
            return;
        }
        let loc = self.ui_locale();
        if !matches!(self.playback_view().kind(), Some(Kind::Video | Kind::Audio)) {
            self.show_toast(
                loc.pick(
                    "请先打开视频或音频，再加载字幕",
                    "Open a video or audio file before loading subtitles",
                ),
                cx,
            );
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(loc.pick("加载外挂字幕", "Load External Subtitle").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let subs: Vec<PathBuf> = paths
                .into_iter()
                .filter(|p| library::is_subtitle(p))
                .collect();
            let _ = this.update(cx, |this, cx| {
                if subs.is_empty() {
                    let loc = this.ui_locale();
                    this.show_toast(
                        loc.pick(
                            "请选择有效的字幕文件（.srt / .ass / .vtt / .sub）",
                            "Select a valid subtitle file (.srt / .ass / .vtt / .sub)",
                        ),
                        cx,
                    );
                    return;
                }
                this.load_subtitles_in_slot(subs, slot, cx);
                this.notify_ui(cx);
            });
        })
        .detach();
    }

    pub(super) fn prev_chapter(&mut self, _: &PrevChapter, _: &mut Window, cx: &mut Context<Self>) {
        let out = self.app.step_chapter(false);
        self.apply_playback_action(out, cx);
    }

    pub(super) fn next_chapter(&mut self, _: &NextChapter, _: &mut Window, cx: &mut Context<Self>) {
        let out = self.app.step_chapter(true);
        self.apply_playback_action(out, cx);
    }

    pub(super) fn next_item(&mut self, _: &OpenNextMedia, _: &mut Window, cx: &mut Context<Self>) {
        if self.document_viewer.is_open() {
            self.next_document_page(cx);
        } else {
            self.step(1, true, cx);
        }
    }

    pub(super) fn prev_item(
        &mut self,
        _: &OpenPreviousMedia,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.document_viewer.is_open() {
            self.previous_document_page(cx);
        } else {
            self.step(-1, true, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seek_hold_uses_only_effective_bare_keys_including_extra_bindings() {
        let mut map = Keymap::default();
        map.import_json(
            r#"{
            "scheme":"iris_default",
            "overrides":{"seek_forward":"shift-d"},
            "extra_bindings":{"seek_forward":["alt-d","f8","g"]}
        }"#,
        )
        .unwrap();
        for scope in [keymap::SCOPE_VIDEO, keymap::SCOPE_AUDIO] {
            assert_eq!(hold_seek_keys(&map, scope), ["f8", "g"]);
        }
        assert!(hold_seek_keys(&map, keymap::SCOPE_IMAGE).is_empty());
        map.import_json(
            r#"{
            "scheme":"iris_default",
            "overrides":{"seek_forward":"shift-d"},
            "extra_bindings":{"seek_forward":["alt-d"]}
        }"#,
        )
        .unwrap();
        assert!(hold_seek_keys(&map, keymap::SCOPE_VIDEO).is_empty());
        assert!(map.reset_binding("seek_forward"));
        assert_eq!(hold_seek_keys(&map, keymap::SCOPE_AUDIO), ["right"]);
    }
}
