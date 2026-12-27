//! Shared temporary hold-to-boost playback speed state machine.
//!
//! Governs both:
//! 1. Opt-in hold-`→` (300ms threshold; taps shorter than 300ms execute a normal
//!    `seek_forward` on key release, while holding ≥ 300ms engages temporary speed boost).
//! 2. The independent bindable `hold_speed_boost` action (0ms immediate engage on press).
//!
//! Temporary speed boosts never mutate persisted baseline speed (`settings.speed`) or
//! [`iris_core::ownership::SessionOwnership`].

use std::time::Duration;

use iris_core::keymap::HeldKey;
use iris_core::settings::HoldSpeedBoostRate;

/// Hold threshold for Right Arrow temporary speed boost before engaging boost.
/// Releasing Right Arrow before this threshold triggers a normal `seek_forward`.
pub const HOLD_RIGHT_SPEED_BOOST_DELAY: Duration = Duration::from_millis(300);

/// Trigger source for an active or pending temporary speed boost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeedBoostTrigger {
    /// Bare Right Arrow held while `hold_right_speed_boost` is enabled (300ms threshold).
    HoldRight,
    /// Direct bindable `hold_speed_boost` shortcut (0ms immediate engage).
    HoldShortcut,
}

/// Reason a pending or active temporary speed boost is cancelled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeedBoostCancelReason {
    /// Window deactivated/blurred, settings disabled the trigger, keymap rebound, or teardown.
    /// A matching `KeyUp` may never arrive, so transition directly back to `Idle` and restore speed.
    ResetToIdle,
    /// Media switched, EOF, paused, error, modal opened, or focus moved inside an active window.
    /// Restore speed immediately and ignore OS key-repeats of the held key until `KeyUp`.
    SuppressUntilRelease,
    /// User or preset explicitly mutated playback speed while boosting.
    /// Keep the new speed (do not revert to `pre_boost_speed`) and ignore OS key-repeats until `KeyUp`.
    SupersededByExplicitSpeedChange,
}

/// UI-facing action after feeding a key/timer event into the temporary speed-boost state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeedBoostInputOutcome {
    /// Event was ignored (e.g. OS key-repeat, ineligible media, or non-matching key-up).
    Ignored,
    /// Execute a normal immediate `seek_forward` step.
    SeekForward,
    /// Start a [`HOLD_RIGHT_SPEED_BOOST_DELAY`] timer tagged with `token`.
    ArmRightHoldTimer { token: u64 },
    /// Temporary speed boost engaged at `rate` (display persistent HUD indicator).
    BoostEngaged { rate: HoldSpeedBoostRate },
    /// Temporary speed boost ended and restored pre-boost speed (clear HUD indicator).
    BoostEnded,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum SpeedBoostState {
    #[default]
    Idle,
    /// Bare Right Arrow is held and awaiting [`HOLD_RIGHT_SPEED_BOOST_DELAY`].
    PendingRightHold { token: u64, key: HeldKey },
    /// Temporary speed boost is actively applied to the playback session.
    Active {
        trigger: SpeedBoostTrigger,
        key: HeldKey,
        pre_boost_speed: f64,
        rate: HoldSpeedBoostRate,
    },
    /// Cancelled mid-hold while window remained active; ignore OS repeats until key-up.
    SuppressedUntilRelease {
        trigger: SpeedBoostTrigger,
        key: HeldKey,
    },
}

/// Authoritative per-window temporary speed-boost state machine held by `PlaybackOrchestrator`.
#[derive(Clone, Debug, Default)]
pub(super) struct TemporarySpeedBoost {
    next_token: u64,
    state: SpeedBoostState,
}

impl TemporarySpeedBoost {
    pub(super) const fn active_rate(&self) -> Option<HoldSpeedBoostRate> {
        match self.state {
            SpeedBoostState::Active { rate, .. } => Some(rate),
            _ => None,
        }
    }

    pub(super) const fn active_trigger(&self) -> Option<SpeedBoostTrigger> {
        match self.state {
            SpeedBoostState::Active { trigger, .. } => Some(trigger),
            _ => None,
        }
    }

    pub(super) const fn is_active(&self) -> bool {
        matches!(self.state, SpeedBoostState::Active { .. })
    }

    pub(super) const fn is_pending_right_hold(&self) -> bool {
        matches!(self.state, SpeedBoostState::PendingRightHold { .. })
    }

    pub(super) const fn pre_boost_speed(&self) -> Option<f64> {
        match self.state {
            SpeedBoostState::Active {
                pre_boost_speed, ..
            } => Some(pre_boost_speed),
            _ => None,
        }
    }

    pub(super) fn pending_right_hold_key(&self) -> Option<&HeldKey> {
        match &self.state {
            SpeedBoostState::PendingRightHold { key, .. } => Some(key),
            _ => None,
        }
    }

    pub(super) fn hold_right_key(&self) -> Option<&HeldKey> {
        match &self.state {
            SpeedBoostState::PendingRightHold { key, .. } => Some(key),
            SpeedBoostState::Active {
                trigger: SpeedBoostTrigger::HoldRight,
                key,
                ..
            }
            | SpeedBoostState::SuppressedUntilRelease {
                trigger: SpeedBoostTrigger::HoldRight,
                key,
                ..
            } => Some(key),
            _ => None,
        }
    }

    pub(super) fn state(&self) -> &SpeedBoostState {
        &self.state
    }

    pub(super) fn arm_right_hold(&mut self, key: HeldKey) -> u64 {
        self.next_token = self.next_token.wrapping_add(1).max(1);
        let token = self.next_token;
        self.state = SpeedBoostState::PendingRightHold { token, key };
        token
    }

    pub(super) fn enter_active(
        &mut self,
        trigger: SpeedBoostTrigger,
        key: HeldKey,
        pre_boost_speed: f64,
        rate: HoldSpeedBoostRate,
    ) {
        self.state = SpeedBoostState::Active {
            trigger,
            key,
            pre_boost_speed,
            rate,
        };
    }

    pub(super) fn enter_suppressed(&mut self, trigger: SpeedBoostTrigger, key: HeldKey) {
        self.state = SpeedBoostState::SuppressedUntilRelease { trigger, key };
    }

    pub(super) fn reset_idle(&mut self) {
        self.state = SpeedBoostState::Idle;
    }

    /// A released automation owner must not be restored when the hold ends.
    pub(super) fn update_pre_boost_speed(&mut self, speed: f64) -> bool {
        if let SpeedBoostState::Active {
            pre_boost_speed, ..
        } = &mut self.state
        {
            *pre_boost_speed = speed;
            true
        } else {
            false
        }
    }

    /// Transitions state for a cancel/interrupt reason, returning the speed to restore (if any)
    /// and whether an active boost HUD was cleared.
    pub(super) fn cancel(&mut self, reason: SpeedBoostCancelReason) -> (Option<f64>, bool) {
        let prev = std::mem::replace(&mut self.state, SpeedBoostState::Idle);
        match (prev, reason) {
            (SpeedBoostState::Idle, _) => (None, false),
            (SpeedBoostState::PendingRightHold { .. }, SpeedBoostCancelReason::ResetToIdle) => {
                (None, false)
            }
            (
                SpeedBoostState::PendingRightHold { key, .. },
                SpeedBoostCancelReason::SuppressUntilRelease
                | SpeedBoostCancelReason::SupersededByExplicitSpeedChange,
            ) => {
                self.state = SpeedBoostState::SuppressedUntilRelease {
                    trigger: SpeedBoostTrigger::HoldRight,
                    key,
                };
                (None, false)
            }
            (
                SpeedBoostState::Active {
                    pre_boost_speed, ..
                },
                SpeedBoostCancelReason::ResetToIdle,
            ) => (Some(pre_boost_speed), true),
            (
                SpeedBoostState::Active {
                    trigger,
                    key,
                    pre_boost_speed,
                    ..
                },
                SpeedBoostCancelReason::SuppressUntilRelease,
            ) => {
                self.state = SpeedBoostState::SuppressedUntilRelease { trigger, key };
                (Some(pre_boost_speed), true)
            }
            (
                SpeedBoostState::Active { trigger, key, .. },
                SpeedBoostCancelReason::SupersededByExplicitSpeedChange,
            ) => {
                self.state = SpeedBoostState::SuppressedUntilRelease { trigger, key };
                (None, true)
            }
            (
                SpeedBoostState::SuppressedUntilRelease { .. },
                SpeedBoostCancelReason::ResetToIdle,
            ) => (None, false),
            (
                SpeedBoostState::SuppressedUntilRelease { trigger, key },
                SpeedBoostCancelReason::SuppressUntilRelease
                | SpeedBoostCancelReason::SupersededByExplicitSpeedChange,
            ) => {
                self.state = SpeedBoostState::SuppressedUntilRelease { trigger, key };
                (None, false)
            }
        }
    }

    /// Reconciles active/pending state against updated settings or keymap bindings, returning
    /// `(restore_speed, was_active)` if the current hold must terminate.
    pub(super) fn reconcile(
        &mut self,
        hold_right_enabled: bool,
        seek_forward_allows_hold: bool,
        keymap_changed: bool,
    ) -> (Option<f64>, bool) {
        let invalidate = match &self.state {
            SpeedBoostState::Idle => false,
            SpeedBoostState::PendingRightHold { .. } => {
                !(hold_right_enabled && seek_forward_allows_hold)
            }
            SpeedBoostState::Active { trigger, .. }
            | SpeedBoostState::SuppressedUntilRelease { trigger, .. } => match trigger {
                SpeedBoostTrigger::HoldRight => !(hold_right_enabled && seek_forward_allows_hold),
                SpeedBoostTrigger::HoldShortcut => keymap_changed,
            },
        };
        if invalidate {
            self.cancel(SpeedBoostCancelReason::ResetToIdle)
        } else {
            (None, false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_superseded_by_explicit_speed_change_reports_was_active_without_restore() {
        let key = HeldKey::from_parts("d", false, false, false, false);
        let mut boost = TemporarySpeedBoost::default();
        assert_eq!(
            boost.cancel(SpeedBoostCancelReason::SupersededByExplicitSpeedChange),
            (None, false)
        );

        boost.enter_active(
            SpeedBoostTrigger::HoldShortcut,
            key.clone(),
            1.25,
            HoldSpeedBoostRate::Two,
        );
        assert!(boost.is_active());
        assert_eq!(
            boost.cancel(SpeedBoostCancelReason::SupersededByExplicitSpeedChange),
            (None, true)
        );
        assert!(!boost.is_active());
        assert!(matches!(
            boost.state(),
            SpeedBoostState::SuppressedUntilRelease {
                trigger: SpeedBoostTrigger::HoldShortcut,
                key: held,
            } if *held == key
        ));
    }
}
