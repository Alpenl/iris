//! Ordinary windows share a snapshot from the one authorized profile. Private
//! sessions and startup recovery keep the player's built-in defaults.
use super::{Desktop, Windows};
use crate::{startup::Mode, ui::feed::MediaTargets};
use gpui::{App, Context, Window};
use iris_app::{Action, LoadId, Phase, State};
use iris_data::config::Preferences;
use std::time::Duration;

const DEFAULT_SEEK_STEP_SECS: f64 = 5.0;
const MAX_SEEK_STEP_SECS: f64 = 86_400.0;

fn sanitize_seek_step(secs: f64) -> Duration {
    if secs.is_finite() && secs > 0.0 {
        Duration::try_from_secs_f64(secs.min(MAX_SEEK_STEP_SECS))
            .ok()
            .filter(|d| !d.is_zero())
            .unwrap_or_else(|| Duration::from_secs_f64(DEFAULT_SEEK_STEP_SECS))
    } else {
        Duration::from_secs_f64(DEFAULT_SEEK_STEP_SECS)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Playback {
    pub(super) step: Duration,
    pub(super) simultaneous: bool,
}

impl From<&Preferences> for Playback {
    fn from(prefs: &Preferences) -> Self {
        Self {
            step: sanitize_seek_step(prefs.seek_step),
            simultaneous: prefs.simultaneous_playback,
        }
    }
}

impl Default for Playback {
    fn default() -> Self {
        Self::from(&Preferences::default())
    }
}

impl Playback {
    fn action(self, mode: Mode, action: Action, state: State) -> Action {
        if mode != Mode::Normal {
            return action;
        }
        let Action::SeekBy(by @ (5 | -5)) = action else {
            return action;
        };
        // Preserve relative commands for consecutive keystrokes. The media
        // protocol expresses fractional seconds only in absolute targets.
        if self.step.subsec_nanos() == 0
            && let Ok(step) = i32::try_from(self.step.as_secs())
        {
            return Action::SeekBy(step * by.signum());
        }
        if by < 0 {
            Action::Seek(state.position.saturating_sub(self.step))
        } else {
            Action::Seek(state.position.saturating_add(self.step))
        }
    }
}

pub(in crate::ui) fn configured_action(
    mode: Mode,
    action: Action,
    state: State,
    cx: &App,
) -> Action {
    cx.try_global::<Windows>()
        .map_or(action, |w| w.playback.action(mode, action, state))
}

impl Desktop {
    pub(in crate::ui) fn started_playing(
        &self,
        id: LoadId,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.mode != Mode::Normal
            || self.player.state().still_image
            || self.reference_mode().preview()
        {
            return;
        }
        let Some(session) = self.profile.as_ref().map(|client| client.session_id()) else {
            return;
        };
        let current = window.window_handle().window_id();
        let windows = cx.global::<Windows>();
        if windows.playback.simultaneous || windows.quitting {
            return;
        }
        // Recompute after releasing the view. First-frame arrival order
        // must never undo a later explicit choice in another window.
        cx.defer(move |cx| {
            let windows = cx.global::<Windows>();
            if windows.quitting || windows.playback.simultaneous {
                return;
            }
            let Some(source) = windows.owners.get(&current) else {
                return;
            };
            let source = source.read(cx);
            if !source.player.is_current(id)
                || source.player.phase() != Phase::Playing
                || source.reference_mode().preview()
                || source
                    .profile
                    .as_ref()
                    .is_none_or(|p| p.session_id() != session)
            {
                return;
            }
            let Some(owner) = cx
                .try_global::<MediaTargets>()
                .and_then(|targets| targets.exclusive_owner(id, session))
            else {
                return;
            };
            let peers: Vec<_> = windows
                .owners
                .values()
                .filter(|peer| peer.entity_id() != owner)
                .cloned()
                .collect();
            for peer in peers {
                peer.update(cx, |view, cx| {
                    if view.mode == Mode::Normal
                        && !view.reference_mode().preview()
                        && view
                            .profile
                            .as_ref()
                            .is_some_and(|p| p.session_id() == session)
                    {
                        view.interrupt_feed(cx);
                    }
                });
            }
        });
    }
}

impl Desktop {
    pub(in crate::ui) fn seek_step(&self, cx: &App) -> f64 {
        cx.try_global::<Windows>()
            .filter(|_| self.mode == Mode::Normal)
            .map_or(5.0, |w| w.playback.step.as_secs_f64())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_windows_use_the_profiles_short_seek_only() {
        let mut rules = Playback::from(&Preferences {
            seek_step: 12.,
            simultaneous_playback: false,
            ..Preferences::default()
        });
        let state = State {
            position: Duration::from_secs(6),
            ..State::default()
        };
        assert!(!rules.simultaneous);
        assert_eq!(
            rules.action(Mode::Normal, Action::SeekBy(-5), state),
            Action::SeekBy(-12)
        );
        assert_eq!(
            rules.action(Mode::Normal, Action::SeekBy(5), state),
            Action::SeekBy(12)
        );
        for action in [
            Action::SeekBy(-30),
            Action::SeekBy(30),
            Action::Toggle,
            Action::Seek(Duration::ZERO),
        ] {
            assert_eq!(rules.action(Mode::Normal, action, state), action);
        }
        rules.step = Duration::from_millis(7500);
        assert_eq!(
            rules.action(Mode::Normal, Action::SeekBy(5), state),
            Action::Seek(Duration::from_millis(13500))
        );
        assert_eq!(
            rules.action(Mode::Normal, Action::SeekBy(-5), state),
            Action::Seek(Duration::ZERO)
        );
        for restricted in [
            Mode::Safe,
            Mode::Private,
            #[cfg(feature = "devtools")]
            Mode::Probe,
        ] {
            assert_eq!(
                rules.action(restricted, Action::SeekBy(5), state),
                Action::SeekBy(5)
            );
        }
    }

    #[test]
    fn invalid_nan_negative_or_zero_seek_steps_fall_back_safely() {
        for invalid in [0.0, -5.0, f64::NAN, f64::NEG_INFINITY, 1e-12] {
            let rules = Playback::from(&Preferences {
                seek_step: invalid,
                ..Preferences::default()
            });
            assert_eq!(rules.step, Duration::from_secs(5));
        }
        let huge = Playback::from(&Preferences {
            seek_step: f64::INFINITY,
            ..Preferences::default()
        });
        assert_eq!(huge.step, Duration::from_secs(5));
        let capped = Playback::from(&Preferences {
            seek_step: 999_999.0,
            ..Preferences::default()
        });
        assert_eq!(capped.step, Duration::from_secs(86_400));
    }
}
