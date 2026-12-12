//! Playback, seek, volume, speed, track, chapter, and queue-step GPUI action
//! adapters delegating all orchestration to [`iris_app::AppModel`].

use std::path::PathBuf;
use std::time::Instant;

use gpui::{Context, PathPromptOptions, Window};
use iris_app::PlaybackActionOutcome;
use iris_core::library::{self, Kind};
use iris_core::settings::OnEof;

use super::WindowShell;
use super::actions::{
    AudioDelayBack, AudioDelayForward, AudioDelayReset, ClearAbLoop, CycleAbLoop, CycleAudio,
    CyclePlaybackMode, CycleSub, FrameBack, FrameForward, LoadSubtitle, NextChapter, OpenNextMedia,
    OpenPreviousMedia, PrevChapter, ResetSpeed, SeekBackwardExact, SeekBackwardLarge,
    SeekForwardExact, SeekForwardLarge, SpeedDown, SpeedUp, SubDelayBack, SubDelayForward,
    SubDelayReset, SubSeekNext, SubSeekPrev, ToggleLoop, ToggleMute, TogglePause, ToggleSubs,
    VolumeDown, VolumeUp,
};

impl WindowShell {
    pub(in crate::ui) fn apply_playback_action(
        &mut self,
        outcome: PlaybackActionOutcome,
        cx: &mut Context<Self>,
    ) {
        if let Some(error) = outcome.error {
            log::warn!("player command failed: {error:#}");
            let loc = self.ui_locale();
            self.show_error_toast(super::strings::errors::player_action_error(loc, &error), cx);
            return;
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
        if let Some(osd) = outcome.osd {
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
        #[cfg(any(debug_assertions, feature = "devtools"))]
        {
            self.pause_dispatches += 1;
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

    pub(super) fn seek_forward(
        &mut self,
        _: &SeekForwardExact,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.seek_relative_step(true);
        self.apply_playback_action(out, cx);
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
        let out = self.app.playback_mut().frame_step(false);
        self.apply_playback_action(out, cx);
    }

    pub(super) fn frame_forward(
        &mut self,
        _: &FrameForward,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.playback_mut().frame_step(true);
        self.apply_playback_action(out, cx);
    }

    pub(super) fn volume_up(&mut self, _: &VolumeUp, _: &mut Window, cx: &mut Context<Self>) {
        self.adjust_volume_by(5., cx);
    }

    pub(super) fn volume_down(&mut self, _: &VolumeDown, _: &mut Window, cx: &mut Context<Self>) {
        self.adjust_volume_by(-5., cx);
    }

    pub(super) fn adjust_volume_by(&mut self, delta: f64, cx: &mut Context<Self>) {
        if let Err(error) = self
            .app
            .playback_mut()
            .adjust_volume_by(delta, Instant::now())
        {
            let prefix = self.ui_locale().pick("操作失败", "Action failed");
            self.show_toast(format!("{prefix} · {error}"), cx);
        }
    }

    pub(super) fn toggle_mute(&mut self, _: &ToggleMute, _: &mut Window, cx: &mut Context<Self>) {
        let out = self.app.playback_mut().toggle_mute();
        self.apply_playback_action(out, cx);
    }

    pub(super) fn speed_down(&mut self, _: &SpeedDown, _: &mut Window, cx: &mut Context<Self>) {
        let out = self
            .app
            .playback_mut()
            .step_speed_shortcut(-1, Instant::now());
        self.apply_playback_action(out, cx);
    }

    pub(super) fn speed_up(&mut self, _: &SpeedUp, _: &mut Window, cx: &mut Context<Self>) {
        let out = self
            .app
            .playback_mut()
            .step_speed_shortcut(1, Instant::now());
        self.apply_playback_action(out, cx);
    }

    pub(super) fn step_speed_fine(&mut self, direction: isize, cx: &mut Context<Self>) {
        let out = self.app.playback_mut().step_speed_fine(direction);
        self.apply_playback_action(out, cx);
    }

    pub(super) fn reset_speed(&mut self, _: &ResetSpeed, _: &mut Window, cx: &mut Context<Self>) {
        let out = self.app.playback_mut().reset_speed();
        self.apply_playback_action(out, cx);
    }

    fn finish_playback_mode_change(
        &mut self,
        osd: String,
        wb: iris_app::WorkbenchDomainChanges,
        queue_changed: bool,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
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
        self.finish_playback_mode_change(osd, wb, queue_changed, window, cx);
    }

    pub(super) fn toggle_loop(
        &mut self,
        _: &ToggleLoop,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let st = self.playback_view().state();
        if !st.loaded || st.is_live {
            return;
        }
        let (mode, wb, queue_changed) = self.app.toggle_single_loop();
        let loc = self.ui_locale();
        let osd = if mode.is_loop_file() {
            loc.pick("单曲循环已开启", "Repeat One On").to_owned()
        } else {
            format!(
                "{} · {}",
                loc.pick("播放模式", "Playback Mode"),
                super::strings::settings::media::on_eof_label(loc, mode),
            )
        };
        self.finish_playback_mode_change(osd, wb, queue_changed, Some(window), cx);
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
        self.finish_playback_mode_change(osd, wb, queue_changed, Some(window), cx);
    }

    pub(super) fn toggle_subs(&mut self, _: &ToggleSubs, _: &mut Window, cx: &mut Context<Self>) {
        let out = self.app.playback_mut().toggle_subtitles();
        self.apply_playback_action(out, cx);
    }

    pub(super) fn cycle_sub(&mut self, _: &CycleSub, _: &mut Window, cx: &mut Context<Self>) {
        let out = self.app.playback_mut().cycle_subtitle_track();
        self.apply_playback_action(out, cx);
    }

    pub(super) fn sub_seek_prev(
        &mut self,
        _: &SubSeekPrev,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.playback_mut().seek_subtitle_cue(false);
        self.apply_playback_action(out, cx);
    }

    pub(super) fn sub_seek_next(
        &mut self,
        _: &SubSeekNext,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.playback_mut().seek_subtitle_cue(true);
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
        self.prompt_load_subtitles(cx);
    }

    pub(in crate::ui) fn prompt_load_subtitles(&mut self, cx: &mut Context<Self>) {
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
            multiple: true,
            prompt: Some(loc.pick("加载外挂字幕", "Load External Subtitles").into()),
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
                this.open_paths(subs, cx);
                this.notify_ui(cx);
            });
        })
        .detach();
    }

    pub(super) fn prev_chapter(&mut self, _: &PrevChapter, _: &mut Window, cx: &mut Context<Self>) {
        let out = self.app.playback_mut().step_chapter(false);
        self.apply_playback_action(out, cx);
    }

    pub(super) fn next_chapter(&mut self, _: &NextChapter, _: &mut Window, cx: &mut Context<Self>) {
        let out = self.app.playback_mut().step_chapter(true);
        self.apply_playback_action(out, cx);
    }

    pub(super) fn next_item(&mut self, _: &OpenNextMedia, _: &mut Window, cx: &mut Context<Self>) {
        self.step(1, true, cx);
    }

    pub(super) fn prev_item(
        &mut self,
        _: &OpenPreviousMedia,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step(-1, true, cx);
    }
}
