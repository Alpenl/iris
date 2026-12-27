//! User and media-key playback commands on [`super::PlaybackOrchestrator`]:
//! A-B loop, play/pause, seek, frame step, volume/mute, speed, loop, subtitle
//! visibility/track/cue/delay, audio track, chapter step, aspect, rotate, and flip.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use iris_core::keymap::HeldKey;
use iris_core::library::{self, Kind};
use iris_core::ownership::{AutomationOutcome, AutomationOwner, ControlledStateKey};
use iris_core::player::{
    AspectMode, Command, TrackKind, TransportEffect, format_time, step_speed, step_speed_by_cents,
};
use iris_core::settings::{
    AudioChannelsMode, AudioEqPreset, AudioPassthroughMode, BOOST_MAX_VOLUME,
    DEFAULT_AUDIO_GAIN_DB, DEFAULT_MAX_VOLUME, DeinterlaceMode, HoldSpeedBoostRate,
    MAX_AUDIO_DELAY, MAX_AUDIO_GAIN_DB, MAX_SUB_DELAY, MAX_SUB_POS, MAX_VIDEO_EQ,
    MIN_AUDIO_GAIN_DB, MIN_SUB_POS, Settings, SpeedStep, VideoEqProfile,
};

use super::ports::{
    EqChannel, MediaKeyInput, MediaKeyOutcome, PlaybackActionOutcome, SessionPort,
    controlled_state_key_for_command,
};
use super::speed_boost::{
    SpeedBoostCancelReason, SpeedBoostInputOutcome, SpeedBoostState, SpeedBoostTrigger,
};
use super::state::{PlaybackClaimState, PlaybackOrchestrator, SpeedShortcutRamp};

/// Maximum gap between an initial key press and the first OS key repeat
/// (covers macOS & Windows "Long" 1000ms repeat-delay settings without false resets).
const SPEED_INITIAL_REPEAT_MAX_GAP: Duration = Duration::from_millis(1200);
/// Maximum gap between subsequent OS key repeats (covers Windows slowest 2.5Hz
/// repeat interval while expiring stale ramps if a key-up event is ever missed).
const SPEED_REPEAT_CONTINUE_MAX_GAP: Duration = Duration::from_millis(600);

impl<S: SessionPort> PlaybackOrchestrator<S> {
    pub(crate) fn execute_command(&mut self, command: Command) -> PlaybackActionOutcome {
        self.execute_with_osd(command, None)
    }

    /// Executes an automation-originated command subject to [`iris_core::ownership::SessionOwnership`].
    /// Suppresses execution on manual takeover, preference override, or unresolved conflict.
    pub fn request_automation_command(
        &mut self,
        owner: AutomationOwner,
        command: Command,
    ) -> (AutomationOutcome, Option<PlaybackActionOutcome>) {
        let Some(key) = controlled_state_key_for_command(&command) else {
            let out = self.execute_command(command);
            return (AutomationOutcome::Applied, Some(out));
        };
        let (session, mut automation) = self.session_and_ownership_mut();
        let (outcome, result) = automation.apply(session, owner, key, command);
        let playback = (outcome.is_applied() || result.is_err()).then(|| PlaybackActionOutcome {
            error: result.err(),
            ..Default::default()
        });
        (outcome, playback)
    }

    fn execute_transport(&mut self, command: Command) -> anyhow::Result<TransportEffect> {
        let forward_frame = matches!(command, Command::FrameStep);
        let (session, mut control) = self.session_and_ownership_mut();
        let effect = session.execute(command)?;
        control.on_transport_executed(forward_frame, effect);
        Ok(effect)
    }

    fn execute_with_osd(&mut self, command: Command, osd: Option<String>) -> PlaybackActionOutcome {
        let sets_speed = matches!(command, Command::SetSpeed(_));
        let is_step = command.transport_effect() == TransportEffect::Step;
        match self.execute_transport(command) {
            Ok(TransportEffect::None) if is_step => PlaybackActionOutcome::default(),
            Ok(effect) => {
                // A successful selection takes over even at the same numeric speed.
                if sets_speed {
                    self.record_user_ownership(ControlledStateKey::PlaybackSpeed);
                }
                PlaybackActionOutcome {
                    repositioned: effect.repositions(),
                    osd,
                    ..Default::default()
                }
            }
            // A failed command never carries its OSD, so a caller that reads
            // `osd` without checking `error` cannot announce a change that
            // did not happen.
            Err(error) => PlaybackActionOutcome {
                error: Some(error),
                ..Default::default()
            },
        }
    }

    pub fn cycle_ab_loop(&mut self) -> PlaybackActionOutcome {
        let st = self.session.state();
        let (command, osd) = match (st.ab_start, st.ab_end) {
            (None, _) => {
                let label = self.locale.pick("A-B 起点", "A-B Set A");
                (
                    Command::CycleAbLoop,
                    format!("{label} · {}", format_time(st.time_pos)),
                )
            }
            (Some(a), None) => {
                let (start, end) = if a <= st.time_pos {
                    (a, st.time_pos)
                } else {
                    (st.time_pos, a)
                };
                let label = self.locale.pick("A-B 循环", "A-B Loop");
                (
                    Command::CycleAbLoop,
                    format!("{label} · {} – {}", format_time(start), format_time(end)),
                )
            }
            (Some(a), Some(b)) => {
                // Once a loop exists, the same shortcut is an endpoint adjustment.  This
                // keeps a seek followed by the shortcut from destroying a carefully selected
                // loop.  `clear_ab_loop` remains the explicit way to remove the range.
                let position = st.time_pos;
                let finite_position = position.is_finite()
                    && position >= 0.
                    && (st.duration <= 0. || position <= st.duration);
                if finite_position && a.is_finite() && b.is_finite() {
                    let (start, end) = if (position - a).abs() <= (position - b).abs() {
                        (position.min(b), position.max(b))
                    } else {
                        (a.min(position), a.max(position))
                    };
                    if start < end {
                        let label = self.locale.pick("A-B 已调整", "A-B Adjusted");
                        (
                            Command::SetAbLoop { start, end },
                            format!("{label} · {} – {}", format_time(start), format_time(end)),
                        )
                    } else {
                        let label = self.locale.pick("A-B 未改变", "A-B Unchanged");
                        return PlaybackActionOutcome {
                            osd: Some(format!("{label} · {}", format_time(position))),
                            ..Default::default()
                        };
                    }
                } else {
                    let label = self.locale.pick("A-B 未改变", "A-B Unchanged");
                    return PlaybackActionOutcome {
                        osd: Some(label.into()),
                        ..Default::default()
                    };
                }
            }
        };
        self.execute_with_osd(command, Some(osd))
    }

    pub fn clear_ab_loop(&mut self) -> PlaybackActionOutcome {
        let osd = self.locale.pick("A-B 循环已清除", "A-B Loop Cleared");
        self.execute_with_osd(Command::ClearAbLoop, Some(osd.into()))
    }

    /// Silently yields active, opening, or pending timed (`Video` / `Audio`) playback to a
    /// sibling window without showing any OSD.
    ///
    /// Returns `true` when this window paused an active/opening/unpausing timed session or
    /// marked an in-flight timed media load to open paused; returns `false` and does nothing
    /// for still photos, idle/failed/ended sessions, or already-paused/already-yielded windows.
    pub fn yield_playback(&mut self, media_load_pending: bool) -> bool {
        let mut yielded_any = false;
        let mut next_gen = self.playback_claim.yielded_load_generation();
        let mut awaiting_ack = self.playback_claim.is_awaiting_pause_ack();
        let unpause_pending = self.playback_claim.is_unpause_pending();

        if media_load_pending
            && !self.pending_uri().is_some_and(|uri| match uri {
                iris_core::media_uri::MediaUri::Local(p) => {
                    library::kind_of(p) == Some(Kind::Photo)
                }
                iris_core::media_uri::MediaUri::Archive { entry, .. } => {
                    library::kind_of(std::path::Path::new(entry)) == Some(Kind::Photo)
                }
                _ => false,
            })
            && next_gen != Some(self.load.generation)
        {
            next_gen = Some(self.load.generation);
            yielded_any = true;
        }
        if self.is_timed_media() {
            let st = self.session.state();
            let active_or_starting =
                !self.playback_claim.is_effectively_paused(st) || unpause_pending;
            if active_or_starting {
                let was_loaded = self.session.is_loaded();
                if self.session.execute(Command::SetPaused(true)).is_ok() {
                    awaiting_ack = true;
                    if !was_loaded {
                        next_gen = Some(self.load.generation);
                    }
                    yielded_any = true;
                }
            }
        }
        if yielded_any {
            self.cancel_temporary_speed_boost(SpeedBoostCancelReason::SuppressUntilRelease);
            self.playback_claim = PlaybackClaimState::Yielded {
                load_generation: next_gen,
                awaiting_pause_ack: awaiting_ack,
            };
        }
        yielded_any
    }

    pub fn toggle_pause(&mut self) -> PlaybackActionOutcome {
        let (cmd, next_paused) = self.playback_claim.toggle_command(self.session.state());
        if next_paused {
            self.cancel_temporary_speed_boost(SpeedBoostCancelReason::SuppressUntilRelease);
        }
        let label = if next_paused {
            self.locale.pick("暂停", "Paused")
        } else {
            self.locale.pick("播放", "Playing")
        };
        let mut out = self.execute_with_osd(cmd, Some(label.into()));
        if out.error.is_none() {
            out.claimed_playback = self
                .playback_claim
                .record_pause_intent(&self.session, next_paused);
        }
        out
    }

    pub(crate) fn seek_relative_step(&mut self, step: f64, forward: bool) -> PlaybackActionOutcome {
        let st = self.session.state();
        if !self.session.is_loaded() || st.is_live {
            return PlaybackActionOutcome::default();
        }
        let (delta, prefix, target) = if forward {
            let target = if st.duration > 0. {
                (st.time_pos + step).min(st.duration)
            } else {
                st.time_pos + step
            };
            (step, "+", target)
        } else {
            (-step, "-", (st.time_pos - step).max(0.))
        };
        let osd = format!("{prefix}{step:.0}s · {}", format_time(target));
        self.execute_with_osd(Command::SeekRelative(delta), Some(osd))
    }

    pub(crate) fn seek_relative_large(
        &mut self,
        base_step: f64,
        forward: bool,
    ) -> PlaybackActionOutcome {
        let step = (base_step * 6.).clamp(15., 120.);
        self.seek_relative_step(step, forward)
    }

    pub(crate) fn seek_absolute(&mut self, seconds: f64) -> PlaybackActionOutcome {
        self.execute_with_osd(Command::SeekAbsolute(seconds), None)
    }

    /// Replays the active track from `0` without reopening the stream.
    pub(crate) fn replay_current(&mut self) -> PlaybackActionOutcome {
        let st = self.session.state();
        if !self.session.is_loaded() || st.is_live || !self.is_timed_media() {
            return PlaybackActionOutcome::default();
        }
        self.eof_advance_guard.reset();
        let was_ended = st.ended;
        let cmd = if was_ended {
            Command::SetPaused(false)
        } else {
            Command::SeekAbsolute(0.0)
        };
        let mut out = self.execute_with_osd(cmd, None);
        if out.error.is_none() && was_ended {
            out.claimed_playback = self
                .playback_claim
                .record_pause_intent(&self.session, false);
        }
        out
    }

    pub(crate) fn frame_step(&mut self, forward: bool) -> PlaybackActionOutcome {
        self.cancel_temporary_speed_boost(SpeedBoostCancelReason::SuppressUntilRelease);
        let (cmd, label) = if forward {
            (Command::FrameStep, self.locale.pick("下一帧", "Next Frame"))
        } else {
            (
                Command::FrameBackStep,
                self.locale.pick("上一帧", "Prev Frame"),
            )
        };
        self.execute_with_osd(cmd, Some(label.into()))
    }

    fn remember_nonzero_volume(&mut self, volume: f64) {
        if volume.is_finite() && volume > 0.5 {
            self.last_nonzero_volume = volume;
        }
    }

    pub fn adjust_volume_by(&mut self, delta: f64, now: Instant) -> Result<(), anyhow::Error> {
        let prev = self.session.state().volume;
        self.remember_nonzero_volume(prev);
        self.session.execute(Command::VolumeBy(delta))?;
        let next = self.session.state().volume;
        self.remember_nonzero_volume(next);
        self.deferred_osd.volume = Some(now);
        Ok(())
    }

    /// Absolute volume (e.g. the dock slider). Announces via the same
    /// deferred "音量 · N%" OSD as [`Self::adjust_volume_by`] once mpv reports it.
    pub fn set_volume(&mut self, volume: f64, now: Instant) -> PlaybackActionOutcome {
        let prev = self.session.state().volume;
        self.remember_nonzero_volume(prev);
        let out = self.execute_with_osd(Command::SetVolume(volume), None);
        if out.error.is_none() {
            let next = self.session.state().volume;
            self.remember_nonzero_volume(next);
            self.deferred_osd.volume = Some(now);
        }
        out
    }

    /// Resets playback volume to `100%` (unmuting if muted) and announces via immediate OSD.
    pub fn reset_volume(&mut self) -> PlaybackActionOutcome {
        let prev = self.session.state().volume;
        self.remember_nonzero_volume(prev);
        self.deferred_osd.volume = None;
        let osd = self.locale.pick("音量 · 100%", "Volume · 100%");
        let out = self.execute_with_osd(Command::SetVolume(DEFAULT_MAX_VOLUME), Some(osd.into()));
        if out.error.is_none() {
            self.remember_nonzero_volume(self.session.state().volume);
        }
        out
    }

    pub fn toggle_mute(&mut self) -> PlaybackActionOutcome {
        let st = self.session.state();
        let effectively_muted = st.muted || st.volume <= 0.5;
        if effectively_muted {
            let label = self.locale.pick("已取消静音", "Unmuted");
            if st.volume <= 0.5 {
                let max_vol = st.max_volume.max(DEFAULT_MAX_VOLUME);
                let restore =
                    if self.last_nonzero_volume.is_finite() && self.last_nonzero_volume > 0.5 {
                        self.last_nonzero_volume.clamp(1.0, max_vol)
                    } else {
                        50.0_f64.min(max_vol)
                    };
                self.execute_with_osd(Command::SetVolume(restore), Some(label.into()))
            } else {
                self.execute_with_osd(Command::ToggleMute, Some(label.into()))
            }
        } else {
            let cur_vol = st.volume;
            self.remember_nonzero_volume(cur_vol);
            let label = self.locale.pick("已静音", "Muted");
            self.execute_with_osd(Command::ToggleMute, Some(label.into()))
        }
    }

    pub fn step_speed(&mut self, direction: isize) -> PlaybackActionOutcome {
        let base = self
            .temp_speed_boost
            .pre_boost_speed()
            .unwrap_or(self.session.state().speed);
        self.speed_ramp = None;
        let next = step_speed(base, direction);
        let prefix = self.locale.pick("倍速", "Speed");
        self.execute_with_osd(
            Command::SetSpeed(next),
            Some(format!("{prefix} · {next:.2}×")),
        )
    }

    /// Nudges playback speed by one configured shortcut step (`step`) and resets any held
    /// shortcut ramp (for Command Palette, custom toolbar buttons, or mouse triggers).
    pub fn step_speed_fine(&mut self, direction: isize, step: SpeedStep) -> PlaybackActionOutcome {
        let base = self
            .temp_speed_boost
            .pre_boost_speed()
            .unwrap_or(self.session.state().speed);
        self.speed_ramp = None;
        let step_cents = step.cents();
        let delta = match direction.cmp(&0) {
            std::cmp::Ordering::Greater => step_cents,
            std::cmp::Ordering::Less => -step_cents,
            std::cmp::Ordering::Equal => return PlaybackActionOutcome::default(),
        };
        let next = step_speed_by_cents(base, delta);
        let prefix = self.locale.pick("倍速", "Speed");
        self.execute_with_osd(
            Command::SetSpeed(next),
            Some(format!("{prefix} · {next:.2}×")),
        )
    }

    /// Keyboard speed-shortcut handler (`SpeedUp` / `SpeedDown`):
    /// - Single tap adjusts speed by `step` (`0.01×` / `0.05×` / `0.10×` / `0.25×`).
    /// - Under `0.01×`, holding smoothly accelerates across three time-normalized
    ///   phases (`0.70×/s` → `1.60×/s` → `3.20×/s`, PotPlayer feel).
    /// - Under coarser steps (`0.05×` / `0.10×` / `0.25×`), holding paces crisp exact
    ///   multiples of `step` (`1.00×/s` → `2.00×/s`).
    /// - Releasing the key (via [`Self::reset_speed_shortcut_ramp`]) immediately
    ///   returns the next press to a single-step tap.
    pub fn step_speed_shortcut(
        &mut self,
        direction: isize,
        step: SpeedStep,
        now: Instant,
    ) -> PlaybackActionOutcome {
        let superseded_baseline = self.temp_speed_boost.pre_boost_speed();
        let dir = match direction.cmp(&0) {
            std::cmp::Ordering::Greater => 1_i8,
            std::cmp::Ordering::Less => -1_i8,
            std::cmp::Ordering::Equal => return PlaybackActionOutcome::default(),
        };
        let step_cents = step.cents();

        let continuing = if superseded_baseline.is_some() {
            None
        } else {
            self.speed_ramp.filter(|ramp| {
                let max_gap = if ramp.repeat_started_at.is_some() {
                    SPEED_REPEAT_CONTINUE_MAX_GAP
                } else {
                    SPEED_INITIAL_REPEAT_MAX_GAP
                };
                ramp.direction == dir
                    && now
                        .checked_duration_since(ramp.last_event_at)
                        .is_some_and(|gap| gap <= max_gap)
            })
        };

        let (delta_cents, next_ramp) = match continuing {
            None => {
                let delta = i32::from(dir) * step_cents;
                let base = superseded_baseline.unwrap_or(self.session.state().speed);
                let next = step_speed_by_cents(base, delta);
                (
                    delta,
                    SpeedShortcutRamp {
                        direction: dir,
                        repeat_started_at: None,
                        last_event_at: now,
                        carry: 0.0,
                        target_speed: next,
                    },
                )
            }
            Some(mut ramp) => {
                let delta = if let Some(repeat_start) = ramp.repeat_started_at {
                    let dt = now
                        .saturating_duration_since(ramp.last_event_at)
                        .as_secs_f64()
                        .clamp(0.005, 0.40);
                    let held = now.saturating_duration_since(repeat_start).as_secs_f64();
                    if step_cents <= 1 {
                        let rate_cents_per_sec = if held < 0.35 {
                            70.0
                        } else if held < 0.85 {
                            160.0
                        } else {
                            320.0
                        };
                        let total = ramp.carry + rate_cents_per_sec * dt;
                        let whole = total.floor() as i32;
                        ramp.carry = total - f64::from(whole);
                        i32::from(dir) * whole
                    } else {
                        let rate_cents_per_sec = if held < 0.50 { 100.0 } else { 200.0 };
                        let total = ramp.carry + rate_cents_per_sec * dt;
                        let units = (total / f64::from(step_cents)).floor() as i32;
                        let consumed = units * step_cents;
                        ramp.carry = total - f64::from(consumed);
                        i32::from(dir) * consumed
                    }
                } else {
                    // First OS repeat event: ramp in cleanly without multiplying
                    // the OS initial repeat delay (~250-1000ms).
                    ramp.repeat_started_at = Some(now);
                    ramp.carry = 0.0;
                    i32::from(dir) * if step_cents <= 1 { 2 } else { step_cents }
                };
                ramp.last_event_at = now;
                ramp.target_speed = step_speed_by_cents(ramp.target_speed, delta);
                (delta, ramp)
            }
        };

        if delta_cents == 0 {
            self.speed_ramp = Some(next_ramp);
            return PlaybackActionOutcome::default();
        }

        let next = next_ramp.target_speed;
        let prefix = self.locale.pick("倍速", "Speed");
        let out = self.execute_with_osd(
            Command::SetSpeed(next),
            Some(format!("{prefix} · {next:.2}×")),
        );
        if out.error.is_none() {
            self.speed_ramp = Some(next_ramp);
        } else {
            self.speed_ramp = None;
        }
        out
    }

    /// Ends any active held speed-shortcut ramp (called on key release or window blur).
    pub fn reset_speed_shortcut_ramp(&mut self) {
        self.speed_ramp = None;
    }

    pub fn set_speed(&mut self, speed: f64) -> PlaybackActionOutcome {
        self.speed_ramp = None;
        let prefix = self.locale.pick("倍速", "Speed");
        self.execute_with_osd(
            Command::SetSpeed(speed),
            Some(format!("{prefix} · {speed:.2}×")),
        )
    }

    pub fn reset_speed(&mut self) -> PlaybackActionOutcome {
        self.speed_ramp = None;
        let osd = self.locale.pick("倍速 · 1.00×", "Speed · 1.00×");
        self.execute_with_osd(Command::SetSpeed(1.), Some(osd.into()))
    }

    fn engage_temporary_speed_boost(
        &mut self,
        trigger: SpeedBoostTrigger,
        key: HeldKey,
        rate: HoldSpeedBoostRate,
    ) -> (SpeedBoostInputOutcome, Option<anyhow::Error>) {
        self.speed_ramp = None;
        let pre_boost_speed = self.sanitized_current_speed();
        match self.session.execute(Command::SetSpeed(rate.multiplier())) {
            Ok(_) => {
                self.temp_speed_boost
                    .enter_active(trigger, key, pre_boost_speed, rate);
                (SpeedBoostInputOutcome::BoostEngaged { rate }, None)
            }
            Err(error) => {
                self.temp_speed_boost.enter_suppressed(trigger, key);
                (SpeedBoostInputOutcome::Ignored, Some(error))
            }
        }
    }

    /// Handles a keyboard `seek_forward` press (`SeekForwardExact`).
    ///
    /// - When `hold_right_enabled` is `false` or `hold_key` is `None` (a modified binding):
    ///   immediately requests a normal seek (preserving 100% original immediate & OS key-repeat seeking).
    /// - When enabled on any unmodified single-key `seek_forward` binding (e.g. `Right` or `D`)
    ///   during active non-live playback: arms a 300ms hold timer tracked on that exact key and
    ///   ignores OS key-repeats until either key-up (< 300ms -> seek) or timeout (>= 300ms -> boost).
    pub fn on_seek_forward_key_down(
        &mut self,
        hold_right_enabled: bool,
        hold_key: Option<HeldKey>,
    ) -> SpeedBoostInputOutcome {
        let Some(key) = hold_key.filter(|_| hold_right_enabled) else {
            if !hold_right_enabled
                && matches!(
                    self.temp_speed_boost.state(),
                    SpeedBoostState::SuppressedUntilRelease {
                        trigger: SpeedBoostTrigger::HoldRight,
                        ..
                    }
                )
            {
                self.temp_speed_boost.reset_idle();
            }
            return SpeedBoostInputOutcome::SeekForward;
        };
        match self.temp_speed_boost.state() {
            SpeedBoostState::PendingRightHold { .. }
            | SpeedBoostState::Active {
                trigger: SpeedBoostTrigger::HoldRight,
                ..
            }
            | SpeedBoostState::SuppressedUntilRelease {
                trigger: SpeedBoostTrigger::HoldRight,
                ..
            } => SpeedBoostInputOutcome::Ignored,
            SpeedBoostState::Active {
                trigger: SpeedBoostTrigger::HoldShortcut,
                ..
            } => SpeedBoostInputOutcome::SeekForward,
            SpeedBoostState::Idle
            | SpeedBoostState::SuppressedUntilRelease {
                trigger: SpeedBoostTrigger::HoldShortcut,
                ..
            } => {
                if !self.can_engage_temporary_speed_boost() {
                    return SpeedBoostInputOutcome::SeekForward;
                }
                let token = self.temp_speed_boost.arm_right_hold(key);
                SpeedBoostInputOutcome::ArmRightHoldTimer { token }
            }
        }
    }

    /// Fires when the 300ms Right Arrow hold timer expires.
    pub fn on_hold_right_timeout(
        &mut self,
        token: u64,
        rate: HoldSpeedBoostRate,
        ui_allows_boost: bool,
    ) -> (SpeedBoostInputOutcome, Option<anyhow::Error>) {
        let key = match self.temp_speed_boost.state() {
            SpeedBoostState::PendingRightHold {
                token: active_token,
                key,
            } if *active_token == token => key.clone(),
            _ => return (SpeedBoostInputOutcome::Ignored, None),
        };
        if !ui_allows_boost || !self.can_engage_temporary_speed_boost() {
            self.temp_speed_boost
                .enter_suppressed(SpeedBoostTrigger::HoldRight, key);
            return (SpeedBoostInputOutcome::Ignored, None);
        }
        self.engage_temporary_speed_boost(SpeedBoostTrigger::HoldRight, key, rate)
    }

    /// Handles a keyboard `hold_speed_boost` press (0ms immediate engage when actively playing).
    pub fn on_hold_speed_boost_key_down(
        &mut self,
        key: HeldKey,
        rate: HoldSpeedBoostRate,
    ) -> (SpeedBoostInputOutcome, Option<anyhow::Error>) {
        match self.temp_speed_boost.state() {
            SpeedBoostState::Active { .. }
            | SpeedBoostState::SuppressedUntilRelease {
                trigger: SpeedBoostTrigger::HoldShortcut,
                ..
            } => (SpeedBoostInputOutcome::Ignored, None),
            SpeedBoostState::Idle
            | SpeedBoostState::PendingRightHold { .. }
            | SpeedBoostState::SuppressedUntilRelease {
                trigger: SpeedBoostTrigger::HoldRight,
                ..
            } => {
                if !self.can_engage_temporary_speed_boost() {
                    self.temp_speed_boost
                        .enter_suppressed(SpeedBoostTrigger::HoldShortcut, key);
                    return (SpeedBoostInputOutcome::Ignored, None);
                }
                self.engage_temporary_speed_boost(SpeedBoostTrigger::HoldShortcut, key, rate)
            }
        }
    }

    /// Handles a root `KeyUpEvent`, either executing a short-tap Right Arrow seek,
    /// ending an active temporary speed boost and restoring exact pre-boost speed, or
    /// clearing post-cancel repeat suppression.
    pub fn on_speed_boost_key_up(
        &mut self,
        released_key: &str,
    ) -> (SpeedBoostInputOutcome, Option<anyhow::Error>) {
        match self.temp_speed_boost.state() {
            SpeedBoostState::Idle => (SpeedBoostInputOutcome::Ignored, None),
            SpeedBoostState::PendingRightHold { key, .. } if key.matches_key_up(released_key) => {
                self.temp_speed_boost.reset_idle();
                (SpeedBoostInputOutcome::SeekForward, None)
            }
            SpeedBoostState::Active {
                key,
                pre_boost_speed,
                ..
            } if key.matches_key_up(released_key) => {
                let restore = *pre_boost_speed;
                self.temp_speed_boost.reset_idle();
                let err = self.finish_speed_hold(restore).err();
                (SpeedBoostInputOutcome::BoostEnded, err)
            }
            SpeedBoostState::SuppressedUntilRelease { key, .. }
                if key.matches_key_up(released_key) =>
            {
                self.temp_speed_boost.reset_idle();
                (SpeedBoostInputOutcome::Ignored, None)
            }
            _ => (SpeedBoostInputOutcome::Ignored, None),
        }
    }

    /// Handles modifier-key releases (`ModifiersChangedEvent`) for modified `hold_speed_boost`
    /// bindings (e.g. `shift-d` when Shift is released before `d`).
    pub fn on_speed_boost_modifiers_changed(
        &mut self,
        shift: bool,
        control: bool,
        alt: bool,
        platform: bool,
    ) -> (SpeedBoostInputOutcome, Option<anyhow::Error>) {
        match self.temp_speed_boost.state() {
            SpeedBoostState::Active {
                key,
                pre_boost_speed,
                ..
            } if key.matches_modifiers_released(shift, control, alt, platform) => {
                let restore = *pre_boost_speed;
                self.temp_speed_boost.reset_idle();
                let err = self.finish_speed_hold(restore).err();
                (SpeedBoostInputOutcome::BoostEnded, err)
            }
            SpeedBoostState::SuppressedUntilRelease { key, .. }
                if key.matches_modifiers_released(shift, control, alt, platform) =>
            {
                self.temp_speed_boost.reset_idle();
                (SpeedBoostInputOutcome::Ignored, None)
            }
            _ => (SpeedBoostInputOutcome::Ignored, None),
        }
    }

    /// Cancels any pending/active temporary speed boost and restores `pre_boost_speed`
    /// (except under [`SpeedBoostCancelReason::SupersededByExplicitSpeedChange`]).
    /// Returns `true` when an active boost HUD was cleared.
    pub fn cancel_temporary_speed_boost(&mut self, reason: SpeedBoostCancelReason) -> bool {
        let (restore_speed, was_active) = self.temp_speed_boost.cancel(reason);
        if reason != SpeedBoostCancelReason::SupersededByExplicitSpeedChange
            && let Some(restore) = restore_speed
            && let Err(error) = self.finish_speed_hold(restore)
        {
            log::warn!("ending temporary speed boost failed: {error:#}");
        }
        was_active
    }

    /// Reconciles active/pending boost state after settings or keymap changes.
    /// Returns `true` when an active boost HUD was cleared.
    pub fn reconcile_temporary_speed_boost(
        &mut self,
        hold_right_enabled: bool,
        seek_forward_allows_hold: bool,
        keymap_changed: bool,
    ) -> bool {
        let (restore_speed, was_active) = self.temp_speed_boost.reconcile(
            hold_right_enabled,
            seek_forward_allows_hold,
            keymap_changed,
        );
        if let Some(restore) = restore_speed
            && let Err(error) = self.finish_speed_hold(restore)
        {
            log::warn!("ending temporary speed boost failed: {error:#}");
        }
        was_active
    }

    pub fn toggle_loop(&mut self) -> PlaybackActionOutcome {
        let st = self.session.state();
        if !self.session.is_loaded() || st.is_live {
            return PlaybackActionOutcome::default();
        }
        let next = !st.loop_file;
        let label = if next {
            self.locale.pick("单曲循环已开启", "Loop On")
        } else {
            self.locale.pick("单曲循环已关闭", "Loop Off")
        };
        self.execute_with_osd(Command::SetLoop(next), Some(label.into()))
    }

    pub fn toggle_subtitles(&mut self) -> PlaybackActionOutcome {
        self.record_user_ownership(ControlledStateKey::SubtitleSelection);
        let has_primary = self.session.selected_track(TrackKind::Sub).is_some();
        let st = self.session.state();
        let has_secondary = !st.secondary_sub.is_empty();
        let next = if has_primary || has_secondary {
            let primary_on = has_primary && st.subs_visible;
            let secondary_on = has_secondary && st.secondary_subs_visible;
            !(primary_on || secondary_on)
        } else {
            !st.subs_visible
        };
        let label = if next {
            self.locale.pick("字幕已显示", "Subtitles Shown")
        } else {
            self.locale.pick("字幕已隐藏", "Subtitles Hidden")
        };
        self.execute_with_osd(Command::ToggleSubtitles, Some(label.into()))
    }

    /// Clears the current media's primary subtitle track (`mpv sid=no`) without
    /// touching the secondary slot or persisting a global `sub_visible = false` lock.
    pub fn clear_primary_subtitle(&mut self) -> PlaybackActionOutcome {
        self.record_user_ownership(ControlledStateKey::SubtitleSelection);
        let label = self.locale.pick("主字幕已关闭", "Primary Sub Off");
        self.execute_with_osd(Command::SelectSubtitle(None), Some(label.into()))
    }

    /// Whether the host shows the subtitle text itself, so mpv must not draw it.
    pub fn withhold_subtitles(&mut self, withheld: bool) {
        self.session.withhold_subtitles(withheld);
    }

    pub fn cycle_subtitle_track(&mut self) -> PlaybackActionOutcome {
        self.record_user_ownership(ControlledStateKey::SubtitleSelection);
        if self.session.tracks_of(TrackKind::Sub).is_empty() {
            return PlaybackActionOutcome {
                osd: Some(
                    self.locale
                        .pick("当前视频没有字幕轨", "No subtitle tracks")
                        .into(),
                ),
                ..Default::default()
            };
        }
        let out = self.execute_with_osd(Command::NextSubtitle, None);
        if out.error.is_none() {
            self.deferred_osd.sub = true;
        }
        out
    }

    /// Explicit subtitle pick. The OSD is resolved now (not via `announce_sub`):
    /// re-picking the active track emits no change event, so a deferred flag
    /// would latch and fire on some later unrelated track change.
    pub fn select_subtitle(&mut self, id: i64) -> PlaybackActionOutcome {
        self.record_user_ownership(ControlledStateKey::SubtitleSelection);
        let osd = self.track_osd(TrackKind::Sub, id, self.locale.pick("字幕", "Subtitle"));
        self.execute_with_osd(Command::SelectSubtitle(Some(id)), osd)
    }

    /// Selects or clears the secondary subtitle track (`mpv secondary-sid`).
    pub fn select_secondary_subtitle(&mut self, id: Option<i64>) -> PlaybackActionOutcome {
        self.record_user_ownership(ControlledStateKey::SubtitleSelection);
        match id {
            Some(track_id) => {
                let osd = self.track_osd(
                    TrackKind::Sub,
                    track_id,
                    self.locale.pick("副字幕", "Secondary Sub"),
                );
                self.execute_with_osd(Command::SelectSecondarySubtitle(Some(track_id)), osd)
            }
            None => self.execute_with_osd(
                Command::SelectSecondarySubtitle(None),
                Some(self.locale.pick("副字幕已关闭", "Secondary Sub Off").into()),
            ),
        }
    }

    pub fn toggle_secondary_subtitles(&mut self) -> PlaybackActionOutcome {
        self.record_user_ownership(ControlledStateKey::SubtitleSelection);
        let next = !self.session.state().secondary_subs_visible;
        let label = if next {
            self.locale.pick("副字幕已显示", "Secondary Sub Shown")
        } else {
            self.locale.pick("副字幕已隐藏", "Secondary Sub Hidden")
        };
        self.execute_with_osd(Command::ToggleSecondarySubtitles, Some(label.into()))
    }

    /// Explicit audio pick; same immediate-OSD rule as [`Self::select_subtitle`].
    pub fn select_audio(&mut self, id: i64) -> PlaybackActionOutcome {
        let osd = self.track_osd(TrackKind::Audio, id, self.locale.pick("音轨", "Audio"));
        self.execute_with_osd(Command::SelectAudio(Some(id)), osd)
    }

    fn track_osd(&self, kind: TrackKind, id: i64, prefix: &str) -> Option<String> {
        let locale = self.locale;
        self.session
            .tracks_of(kind)
            .into_iter()
            .find(|tr| tr.id == id)
            .map(|tr| format!("{prefix} · {}", crate::i18n::track_label(locale, tr)))
    }

    pub(crate) fn seek_subtitle_cue(&mut self, next: bool) -> PlaybackActionOutcome {
        if self.session.selected_track(TrackKind::Sub).is_none() {
            return PlaybackActionOutcome {
                osd: Some(
                    self.locale
                        .pick("请先选择字幕轨道", "Select a subtitle track first")
                        .into(),
                ),
                ..Default::default()
            };
        }
        let cmd = if next {
            Command::SubSeekNext
        } else {
            Command::SubSeekPrev
        };
        self.execute_with_osd(cmd, None)
    }

    pub fn adjust_sub_delay(&mut self, delta_sec: f64) -> PlaybackActionOutcome {
        let next = (((self.session.state().sub_delay + delta_sec) * 100.).round() / 100.)
            .clamp(-MAX_SUB_DELAY, MAX_SUB_DELAY);
        let prefix = self.locale.pick("字幕偏移", "Sub Delay");
        self.execute_with_osd(
            Command::SetSubDelay(next),
            Some(format!("{prefix} · {next:+.1}s")),
        )
    }

    pub fn reset_sub_delay(&mut self) -> PlaybackActionOutcome {
        let osd = self.locale.pick("字幕偏移 · 0.0s", "Sub Delay · 0.0s");
        self.execute_with_osd(Command::SetSubDelay(0.), Some(osd.into()))
    }

    pub fn set_sub_pos(&mut self, pos: i64) -> PlaybackActionOutcome {
        let clamped = pos.clamp(MIN_SUB_POS, MAX_SUB_POS);
        let prefix = self.locale.pick("字幕位置", "Sub Position");
        self.execute_with_osd(
            Command::SetSubPos(clamped),
            Some(format!("{prefix} · {clamped}%")),
        )
    }

    pub fn set_secondary_sub_pos(&mut self, pos: i64, clearance: i64) -> PlaybackActionOutcome {
        let announced = pos.clamp(MIN_SUB_POS, MAX_SUB_POS);
        let effective = announced + clearance.max(0);
        let prefix = self.locale.pick("副字幕位置", "Secondary Sub Position");
        self.push_secondary_sub_pos(effective, Some(format!("{prefix} · {announced}%")))
    }

    /// Pushes an explicit effective secondary subtitle position to mpv and
    /// optionally announces it (a failed command never carries its OSD).
    pub fn push_secondary_sub_pos(
        &mut self,
        effective: i64,
        osd: Option<String>,
    ) -> PlaybackActionOutcome {
        let command = Command::SetSecondarySubPos(effective.clamp(MIN_SUB_POS, MAX_SUB_POS));
        match osd {
            Some(osd) => self.execute_with_osd(command, Some(osd)),
            None => self.execute_command(command),
        }
    }

    /// Pushes the effective secondary subtitle position without user feedback
    /// (used for the transient overlay-titlebar clearance and stacked layout).
    pub fn apply_secondary_sub_pos(&mut self, effective: i64) -> PlaybackActionOutcome {
        self.push_secondary_sub_pos(effective, None)
    }

    pub fn adjust_audio_delay(&mut self, delta_sec: f64) -> PlaybackActionOutcome {
        let next = (((self.session.state().audio_delay + delta_sec) * 100.).round() / 100.)
            .clamp(-MAX_AUDIO_DELAY, MAX_AUDIO_DELAY);
        let prefix = self.locale.pick("音画同步", "Audio Delay");
        self.execute_with_osd(
            Command::SetAudioDelay(next),
            Some(format!("{prefix} · {next:+.2}s")),
        )
    }

    pub fn reset_audio_delay(&mut self) -> PlaybackActionOutcome {
        let osd = self.locale.pick("音画同步 · 0.00s", "Audio Delay · 0.00s");
        self.execute_with_osd(Command::SetAudioDelay(0.), Some(osd.into()))
    }

    pub fn set_volume_boost(&mut self, enable: bool) -> PlaybackActionOutcome {
        let osd = if enable {
            let prefix = self.locale.pick("音量增益", "Volume Boost");
            format!("{prefix} · {:.0}%", BOOST_MAX_VOLUME)
        } else {
            self.locale
                .pick("音量增益 · 关闭", "Volume Boost · Off")
                .into()
        };
        self.execute_with_osd(Command::SetVolumeBoost(enable), Some(osd))
    }

    pub fn set_audio_pitch_correction(&mut self, enable: bool) -> PlaybackActionOutcome {
        self.execute_with_osd(Command::SetAudioPitchCorrection(enable), None)
    }

    pub fn set_deinterlace(&mut self, mode: DeinterlaceMode) -> PlaybackActionOutcome {
        self.record_user_ownership(ControlledStateKey::Deinterlace);
        let prefix = self.locale.pick("去隔行", "Deinterlace");
        let val = crate::i18n::deinterlace_label(self.locale, mode);
        self.execute_with_osd(
            Command::SetDeinterlace(mode),
            Some(format!("{prefix} · {val}")),
        )
    }

    pub fn set_audio_channels(&mut self, mode: AudioChannelsMode) -> PlaybackActionOutcome {
        let prefix = self.locale.pick("声道", "Channels");
        let val = crate::i18n::audio_channels_label(self.locale, mode);
        self.execute_with_osd(
            Command::SetAudioChannels(mode),
            Some(format!("{prefix} · {val}")),
        )
    }

    pub fn set_audio_passthrough(&mut self, mode: AudioPassthroughMode) -> PlaybackActionOutcome {
        let prefix = self.locale.pick("源码透传", "Passthrough");
        let val = crate::i18n::audio_passthrough_label(self.locale, mode);
        self.execute_with_osd(
            Command::SetAudioPassthrough(mode),
            Some(format!("{prefix} · {val}")),
        )
    }

    pub fn set_audio_normalize_downmix(&mut self, enable: bool) -> PlaybackActionOutcome {
        let osd = if enable {
            self.locale
                .pick("混音音量归一化 · 开启", "Normalize Downmix · On")
        } else {
            self.locale
                .pick("混音音量归一化 · 关闭", "Normalize Downmix · Off")
        };
        self.execute_with_osd(Command::SetAudioNormalizeDownmix(enable), Some(osd.into()))
    }

    pub fn set_audio_downmix_levels(
        &mut self,
        center_db: f64,
        surround_db: f64,
        lfe_downmix: bool,
        osd: Option<String>,
    ) -> PlaybackActionOutcome {
        self.execute_with_osd(
            Command::SetAudioDownmixLevels {
                center_db,
                surround_db,
                lfe_downmix,
            },
            osd,
        )
    }

    pub fn set_audio_gain_db(&mut self, gain_db: f64) -> PlaybackActionOutcome {
        let gain = if gain_db.is_finite() {
            let rounded = (gain_db * 10.0).round() / 10.0;
            let clamped = rounded.clamp(MIN_AUDIO_GAIN_DB, MAX_AUDIO_GAIN_DB);
            if clamped.abs() < 0.05 { 0.0 } else { clamped }
        } else {
            DEFAULT_AUDIO_GAIN_DB
        };
        let prefix = self.locale.pick("音频增益", "Audio Gain");
        let osd = if gain == 0.0 {
            format!("{prefix} · 0.0 dB")
        } else {
            format!("{prefix} · {gain:+.1} dB")
        };
        self.execute_with_osd(Command::SetAudioGainDb(gain), Some(osd))
    }

    pub fn set_audio_eq_preset(&mut self, preset: AudioEqPreset) -> PlaybackActionOutcome {
        self.record_user_ownership(ControlledStateKey::AudioEq);
        let prefix = self.locale.pick("音效", "Audio EQ");
        let val = crate::i18n::audio_eq_preset_label(self.locale, preset);
        self.execute_with_osd(
            Command::SetAudioEqPreset(preset),
            Some(format!("{prefix} · {val}")),
        )
    }

    pub fn apply_sub_style(
        &mut self,
        settings: &Settings,
        osd: Option<String>,
    ) -> PlaybackActionOutcome {
        self.execute_with_osd(
            Command::SetSubStyle {
                font: settings.sub_font.clone(),
                border_size: settings.sub_border_size,
                shadow_offset: settings.sub_shadow_offset,
                back_opacity: settings.sub_back_opacity,
                ass_override: settings.sub_ass_override,
            },
            osd,
        )
    }

    pub fn cycle_audio_track(&mut self) -> PlaybackActionOutcome {
        if self.session.tracks_of(TrackKind::Audio).len() <= 1 {
            return PlaybackActionOutcome {
                osd: Some(
                    self.locale
                        .pick("当前媒体没有其他音轨", "No other audio tracks")
                        .into(),
                ),
                ..Default::default()
            };
        }
        let out = self.execute_with_osd(Command::NextAudio, None);
        if out.error.is_none() {
            self.deferred_osd.audio = true;
        }
        out
    }

    pub(crate) fn step_chapter(&mut self, next: bool) -> PlaybackActionOutcome {
        if self.session.state().chapters.is_empty() {
            return PlaybackActionOutcome {
                osd: Some(self.locale.pick("当前媒体没有章节", "No chapters").into()),
                ..Default::default()
            };
        }
        let (cmd, label) = if next {
            (
                Command::NextChapter,
                self.locale.pick("下一章节", "Next Chapter"),
            )
        } else {
            (
                Command::PrevChapter,
                self.locale.pick("上一章节", "Prev Chapter"),
            )
        };
        self.execute_with_osd(cmd, Some(label.into()))
    }

    pub fn set_aspect(&mut self, mode: AspectMode) -> PlaybackActionOutcome {
        self.record_user_ownership(ControlledStateKey::AspectRatio);
        let prefix = self.locale.pick("画面比例", "Aspect");
        let val = crate::i18n::aspect_label(self.locale, mode);
        self.execute_with_osd(Command::SetAspect(mode), Some(format!("{prefix} · {val}")))
    }

    /// Sets one EQ channel to `value` (clamped to mpv's −100..=100), carrying the
    /// other three over from current state so callers never assemble `SetVideoEq`.
    pub fn set_video_eq(&mut self, channel: EqChannel, value: i64) -> PlaybackActionOutcome {
        let clamped = value.clamp(-MAX_VIDEO_EQ, MAX_VIDEO_EQ);
        let st = self.session.state();
        let pick = |ch: EqChannel| {
            if ch == channel { clamped } else { ch.value(st) }
        };
        let command = Command::SetVideoEq {
            brightness: pick(EqChannel::Brightness),
            contrast: pick(EqChannel::Contrast),
            saturation: pick(EqChannel::Saturation),
            gamma: pick(EqChannel::Gamma),
        };
        let osd = format!("{} · {clamped:+}", channel.label(self.locale));
        self.execute_with_osd(command, Some(osd))
    }

    pub fn step_video_eq(&mut self, channel: EqChannel, delta: i64) -> PlaybackActionOutcome {
        let current = channel.value(self.session.state());
        self.set_video_eq(channel, current.saturating_add(delta))
    }

    pub fn apply_video_eq_profile(&mut self, profile: VideoEqProfile) -> PlaybackActionOutcome {
        let prefix = self.locale.pick("画面预设", "Video Preset");
        let val = crate::i18n::video_eq_profile_label(self.locale, profile);
        self.execute_with_osd(
            Command::ApplyVideoEqProfile(profile),
            Some(format!("{prefix} · {val}")),
        )
    }

    pub fn reset_video_eq(&mut self) -> PlaybackActionOutcome {
        let osd = self.locale.pick("画面均衡已重置", "Video EQ Reset");
        self.execute_with_osd(Command::ResetVideoEq, Some(osd.into()))
    }

    pub(crate) fn select_chapter(&mut self, index: usize) -> PlaybackActionOutcome {
        self.execute_with_osd(Command::SelectChapter(index), None)
    }

    pub fn cycle_aspect(&mut self) -> PlaybackActionOutcome {
        self.record_user_ownership(ControlledStateKey::AspectRatio);
        let next = self.session.state().aspect.next();
        let prefix = self.locale.pick("画面比例", "Aspect");
        let val = crate::i18n::aspect_label(self.locale, next);
        self.execute_with_osd(Command::SetAspect(next), Some(format!("{prefix} · {val}")))
    }

    /// A pending or failed new photo can leave the last successful session
    /// visible. A transform must never be sent to that previous picture.
    pub fn can_rotate_or_flip(&self) -> bool {
        self.pending_uri().is_none()
            && self.failed_photo_uri().is_none()
            && matches!(self.session.kind(), Some(Kind::Photo | Kind::Video))
            && !self.session.is_failed()
    }

    pub fn rotate_media(&mut self, degrees: i64, label: &'static str) -> PlaybackActionOutcome {
        if !self.can_rotate_or_flip() {
            return PlaybackActionOutcome::default();
        }
        match self.session.execute(Command::RotateMedia(degrees)) {
            Ok(_) => PlaybackActionOutcome {
                osd: Some(label.into()),
                reset_image_view: true,
                ..Default::default()
            },
            Err(error) => PlaybackActionOutcome {
                error: Some(error),
                ..Default::default()
            },
        }
    }

    pub fn flip_display_axis(&mut self, horizontal: bool) -> PlaybackActionOutcome {
        if !self.can_rotate_or_flip() {
            return PlaybackActionOutcome::default();
        }
        let command = if horizontal {
            Command::ToggleHFlip
        } else {
            Command::ToggleVFlip
        };
        if let Err(error) = self.session.execute(command) {
            return PlaybackActionOutcome {
                error: Some(error),
                ..Default::default()
            };
        }
        let (hflip, vflip) = self.session.display_flips();
        let on = if horizontal { hflip } else { vflip };
        let label = match (horizontal, on) {
            (true, true) => self.locale.pick("水平镜像", "Flip Horizontal"),
            (true, false) => self.locale.pick("还原水平镜像", "Unflip Horizontal"),
            (false, true) => self.locale.pick("垂直镜像", "Flip Vertical"),
            (false, false) => self.locale.pick("还原垂直镜像", "Unflip Vertical"),
        };
        PlaybackActionOutcome {
            osd: Some(label.into()),
            flip_pan_axis: Some(usize::from(!horizontal)),
            ..Default::default()
        }
    }

    /// Requests a tracked mpv screenshot and returns its command receipt id.
    /// Completion arrives on [`super::PlaybackEventReport::completed_screenshots`]
    /// once mpv finishes writing and flushing the file.
    pub fn screenshot(
        &mut self,
        path: PathBuf,
        with_subs: bool,
        copy_to_clipboard: bool,
    ) -> anyhow::Result<u64> {
        let receipt = self.session.request_screenshot(path, with_subs)?;
        if receipt != 0 {
            self.pending_screenshot_clipboard
                .insert(receipt, copy_to_clipboard);
        }
        Ok(receipt)
    }

    pub(crate) fn seek_percent(&mut self, pct: f64, exact: bool) -> anyhow::Result<bool> {
        let cmd = if exact {
            Command::SeekPercent(pct)
        } else {
            Command::SeekPercentFast(pct)
        };
        let repositioned = self.execute_transport(cmd)?.repositions();
        if repositioned {
            self.eof_advance_guard.arm_scrub_seek();
        }
        Ok(repositioned)
    }

    pub fn transform_view(&mut self, zoom: f64, pan: [f64; 2]) -> anyhow::Result<()> {
        self.session.transform(zoom, pan)
    }

    pub fn set_subtitle_inset(&mut self, logical_inset: f64, viewport_height: f64) {
        self.session.subtitle_inset(logical_inset, viewport_height);
    }

    /// Resolves a platform [`MediaKeyInput`] against current session state.
    pub(crate) fn handle_media_key(&mut self, key: MediaKeyInput) -> MediaKeyOutcome {
        let state = self.session.state();
        let effectively_paused = self.playback_claim.is_effectively_paused(state);
        let (cmd, pause_intent) = match key {
            MediaKeyInput::Play if effectively_paused => {
                (Some(Command::SetPaused(false)), Some(false))
            }
            MediaKeyInput::Play => (None, None),
            MediaKeyInput::Pause if !effectively_paused => {
                (Some(Command::SetPaused(true)), Some(true))
            }
            MediaKeyInput::Pause => (None, None),
            MediaKeyInput::Toggle => {
                let (cmd, target) = self.playback_claim.toggle_command(state);
                (Some(cmd), Some(target))
            }
            MediaKeyInput::Next => return MediaKeyOutcome::StepQueue { delta: 1 },
            MediaKeyInput::Prev => return MediaKeyOutcome::StepQueue { delta: -1 },
            MediaKeyInput::Seek(seconds) => (Some(Command::SeekAbsolute(seconds)), None),
        };
        let Some(command) = cmd else {
            return MediaKeyOutcome::Ignored;
        };
        if pause_intent == Some(true) {
            self.cancel_temporary_speed_boost(SpeedBoostCancelReason::SuppressUntilRelease);
        }
        match self.execute_transport(command) {
            Ok(TransportEffect::None) if pause_intent.is_none() => MediaKeyOutcome::Ignored,
            Ok(_) => {
                let claimed_playback = pause_intent.is_some_and(|target_paused| {
                    self.playback_claim
                        .record_pause_intent(&self.session, target_paused)
                });
                MediaKeyOutcome::Executed { claimed_playback }
            }
            Err(err) => MediaKeyOutcome::Failed(err),
        }
    }
}
