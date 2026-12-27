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

/// Pure key/modifier descriptor used to match key-up and modifier-release events without
/// coupling `iris-app` to GPUI types.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldBoostKey {
    pub key: String,
    pub requires_shift: bool,
    pub requires_control: bool,
    pub requires_alt: bool,
    pub requires_platform: bool,
}

fn unshifted_us_symbol(key: &str) -> Option<&'static str> {
    Some(match key {
        "!" => "1",
        "@" => "2",
        "#" => "3",
        "$" => "4",
        "%" => "5",
        "^" => "6",
        "&" => "7",
        "*" => "8",
        "(" => "9",
        ")" => "0",
        "_" => "-",
        "+" => "=",
        "{" => "[",
        "}" => "]",
        "|" => "\\",
        ":" => ";",
        "\"" => "'",
        "<" => ",",
        ">" => ".",
        "?" => "/",
        "~" => "`",
        _ => return None,
    })
}

fn normalize_release_key(raw: &str) -> &str {
    if raw == " " {
        return "space";
    }
    if raw.eq_ignore_ascii_case("arrowright") {
        "right"
    } else if raw.eq_ignore_ascii_case("arrowleft") {
        "left"
    } else if raw.eq_ignore_ascii_case("arrowup") {
        "up"
    } else if raw.eq_ignore_ascii_case("arrowdown") {
        "down"
    } else if raw.eq_ignore_ascii_case("return") {
        "enter"
    } else if raw.eq_ignore_ascii_case("esc") {
        "escape"
    } else if raw.eq_ignore_ascii_case("pgup") {
        "pageup"
    } else if raw.eq_ignore_ascii_case("pgdn") {
        "pagedown"
    } else if raw.eq_ignore_ascii_case("del") {
        "delete"
    } else if raw.eq_ignore_ascii_case("ins") {
        "insert"
    } else {
        raw
    }
}

impl HeldBoostKey {
    pub fn bare(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            requires_shift: false,
            requires_control: false,
            requires_alt: false,
            requires_platform: false,
        }
    }

    pub fn right_arrow() -> Self {
        Self::bare("right")
    }

    pub const fn has_modifiers(&self) -> bool {
        self.requires_shift || self.requires_control || self.requires_alt || self.requires_platform
    }

    pub fn from_parts(
        key: impl Into<String>,
        shift: bool,
        control: bool,
        alt: bool,
        platform: bool,
    ) -> Self {
        let key = key.into();
        let shifted_symbol =
            unshifted_us_symbol(&key).is_some() || key.chars().any(char::is_uppercase);
        Self {
            key,
            requires_shift: shift || shifted_symbol,
            requires_control: control,
            requires_alt: alt,
            requires_platform: platform,
        }
    }

    pub fn matches_key_up(&self, released_key: &str) -> bool {
        let held = normalize_release_key(&self.key);
        let released = normalize_release_key(released_key);
        if released.eq_ignore_ascii_case(held) {
            return true;
        }
        if unshifted_us_symbol(held).is_some_and(|base| released.eq_ignore_ascii_case(base))
            || unshifted_us_symbol(released).is_some_and(|base| held.eq_ignore_ascii_case(base))
        {
            return true;
        }
        let lower = released.to_ascii_lowercase();
        (self.requires_shift && lower == "shift")
            || (self.requires_control && matches!(lower.as_str(), "control" | "ctrl"))
            || (self.requires_alt && matches!(lower.as_str(), "alt" | "option"))
            || (self.requires_platform
                && matches!(
                    lower.as_str(),
                    "platform" | "cmd" | "super" | "win" | "meta"
                ))
    }

    pub const fn matches_modifiers_released(
        &self,
        shift: bool,
        control: bool,
        alt: bool,
        platform: bool,
    ) -> bool {
        (self.requires_shift && !shift)
            || (self.requires_control && !control)
            || (self.requires_alt && !alt)
            || (self.requires_platform && !platform)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum SpeedBoostState {
    #[default]
    Idle,
    /// Bare Right Arrow is held and awaiting [`HOLD_RIGHT_SPEED_BOOST_DELAY`].
    PendingRightHold { token: u64, key: HeldBoostKey },
    /// Temporary speed boost is actively applied to the playback session.
    Active {
        trigger: SpeedBoostTrigger,
        key: HeldBoostKey,
        pre_boost_speed: f64,
        rate: HoldSpeedBoostRate,
    },
    /// Cancelled mid-hold while window remained active; ignore OS repeats until key-up.
    SuppressedUntilRelease {
        trigger: SpeedBoostTrigger,
        key: HeldBoostKey,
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

    pub(super) fn pending_right_hold_key(&self) -> Option<&HeldBoostKey> {
        match &self.state {
            SpeedBoostState::PendingRightHold { key, .. } => Some(key),
            _ => None,
        }
    }

    pub(super) fn hold_right_key(&self) -> Option<&HeldBoostKey> {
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

    pub(super) fn arm_right_hold(&mut self, key: HeldBoostKey) -> u64 {
        self.next_token = self.next_token.wrapping_add(1).max(1);
        let token = self.next_token;
        self.state = SpeedBoostState::PendingRightHold { token, key };
        token
    }

    pub(super) fn enter_active(
        &mut self,
        trigger: SpeedBoostTrigger,
        key: HeldBoostKey,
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

    pub(super) fn enter_suppressed(&mut self, trigger: SpeedBoostTrigger, key: HeldBoostKey) {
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
    fn held_boost_key_matches_aliases_shifted_symbols_and_modifiers() {
        let right = HeldBoostKey::right_arrow();
        assert!(right.matches_key_up("right"));
        assert!(right.matches_key_up("ArrowRight"));
        assert!(!right.matches_key_up("left"));
        assert!(!right.matches_modifiers_released(false, false, false, false));

        let shifted = HeldBoostKey::from_parts("d", true, false, false, false);
        assert!(shifted.matches_key_up("d"));
        assert!(shifted.matches_key_up("D"));
        assert!(shifted.matches_key_up("shift"));
        assert!(!shifted.matches_key_up("control"));
        assert!(shifted.matches_modifiers_released(false, false, false, false));
        assert!(!shifted.matches_modifiers_released(true, false, false, false));

        let bang = HeldBoostKey::from_parts("!", false, false, false, false);
        assert!(bang.matches_key_up("!"));
        assert!(bang.matches_key_up("1"));
        assert!(bang.matches_key_up("shift"));
        assert!(bang.matches_modifiers_released(false, false, false, false));

        let chord = HeldBoostKey::from_parts("d", false, true, false, false);
        assert!(chord.matches_key_up("ctrl"));
        assert!(chord.matches_key_up("control"));
        assert!(chord.matches_modifiers_released(false, false, false, false));
        assert!(!chord.matches_modifiers_released(false, true, false, false));
    }

    #[test]
    fn cancel_superseded_by_explicit_speed_change_reports_was_active_without_restore() {
        let key = HeldBoostKey::from_parts("d", false, false, false, false);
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
