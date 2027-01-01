//! Process media control is independent of keyboard focus and reading views.
//! The adapter retains the owner of each LoadId, never a "current window".
use crate::{Action, Command, LoadId, OpenRequest, Phase, Receipt};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PauseState {
    Waiting,
    Confirmed,
    Invalid,
}

/// Capture when a user operation starts, before waiting for input or media.
/// Even a second command on the same load invalidates a deferred request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    target: Option<LoadId>,
    order: u64,
}

struct Interruption {
    command: Command,
    applied: bool,
    confirmed: bool,
    returned: bool,
}

/// A successful command can arrive before its corresponding clock. Sending
/// another automatic toggle during that gap would undo the first one.
struct Transition {
    command: Command,
    destination: Phase,
    applied: bool,
}

struct Session {
    id: LoadId,
    phase: Phase,
    opening: Option<u64>,
    rank: u64,
    user: Vec<(Command, u64)>,
    pause: Option<Interruption>,
    transition: Option<Transition>,
}

/// Only successful commands claim control. Keep their original issue order
/// so an old window's late reply cannot outrank a more recent user action.
#[derive(Default)]
pub struct TransportTargets {
    sessions: Vec<Session>,
    target: Option<LoadId>,
    sequence: u64,
}

impl TransportTargets {
    fn session(&self, id: LoadId) -> Option<&Session> {
        self.sessions.iter().find(|s| s.id == id)
    }

    fn session_mut(&mut self, id: LoadId) -> Option<&mut Session> {
        self.sessions.iter_mut().find(|s| s.id == id)
    }

    fn slot(&mut self, id: LoadId) -> &mut Session {
        if !self.sessions.iter().any(|s| s.id == id) {
            self.sessions.push(Session {
                id,
                phase: Phase::Opening,
                opening: None,
                rank: 0,
                user: Vec::new(),
                pause: None,
                transition: None,
            });
        }
        self.session_mut(id).expect("inserted session")
    }

    /// Bind the original gesture, not the completion time of a grant.
    /// Browser focus, preview and automatic queue changes never call this.
    pub fn selected(&mut self, request: &OpenRequest) {
        self.sequence = self.sequence.saturating_add(1);
        self.slot(request.id()).opening = Some(request.order);
    }

    /// Same queue, next load. Preserve an earned order without accepting
    /// deliveries from the former file or outranking a newer explicit play.
    pub fn advance(&mut self, old: Option<LoadId>, next: LoadId) {
        let rank = old.and_then(|old| {
            let rank = self.session(old).map(|s| s.rank);
            self.retire(old);
            rank
        });
        self.slot(next).opening = rank.filter(|&rank| rank > 0);
    }

    /// Call after the media channel accepted a user command. Automatic
    /// operations use the same channel but do not call this method.
    pub fn submitted(&mut self, command: Command) {
        let id = command.id();
        self.exclude(id);
        if matches!(command.action(), Action::Toggle | Action::Replay) {
            let s = self.slot(id);
            let from = s.transition.as_ref().map_or(s.phase, |t| t.destination);
            let dest = if from == Phase::Playing && command.action() == Action::Toggle {
                Phase::Paused
            } else {
                Phase::Playing
            };
            self.start_transition(command, dest);
        }
        if let Some(order) = crate::playback_order() {
            self.sequence = self.sequence.saturating_add(1);
            self.slot(id).user.push((command, order));
        }
    }

    pub fn target(&self) -> Option<LoadId> {
        self.target
    }

    pub fn selection(&self) -> Selection {
        Selection {
            target: self.target,
            order: self.sequence,
        }
    }

    pub fn playing_target(&self) -> Option<LoadId> {
        self.target
            .filter(|&id| self.session(id).is_some_and(|s| s.phase == Phase::Playing))
    }

    /// An exclusive start can arrive out of order. The most recent explicit
    /// choice (even a pause) wins within the same profile. An automatic load
    /// without a selected owner can play without claiming the media keys.
    pub fn exclusive_owner(
        &self,
        started: LoadId,
        eligible: impl Fn(LoadId) -> bool,
    ) -> Option<LoadId> {
        if !eligible(started) || self.session(started)?.phase != Phase::Playing {
            return None;
        }
        Some(
            self.target
                .filter(|&id| eligible(id))
                .or_else(|| self.latest_playing(eligible))
                .unwrap_or(started),
        )
    }

    // A request can already be in flight when the local key is captured.
    // Invalidate it on every change of owner, even on an A -> B -> A return.
    fn bind(&mut self, owner: Option<LoadId>) {
        if self.target != owner {
            self.target = owner;
            self.sequence = self.sequence.saturating_add(1);
        }
    }

    fn latest_playing(&self, eligible: impl Fn(LoadId) -> bool) -> Option<LoadId> {
        self.sessions
            .iter()
            .filter(|s| s.phase == Phase::Playing && s.rank > 0 && eligible(s.id))
            .max_by_key(|s| s.rank)
            .map(|s| s.id)
    }

    pub fn retire(&mut self, id: LoadId) {
        self.sessions.retain(|s| s.id != id);
        if self.target == Some(id) {
            self.bind(self.latest_playing(|_| true));
        }
    }

    /// Only accepted observations are supplied here. Returning a command
    /// means its requester already left while the pause was in flight.
    pub fn observe(&mut self, id: LoadId, phase: Phase, receipts: &[Receipt]) -> Option<Command> {
        if matches!(phase, Phase::Failed | Phase::Closed | Phase::Empty) {
            self.retire(id);
            return None;
        }
        let session = self.session_mut(id)?;
        session.phase = phase;
        let mut rank = if matches!(phase, Phase::Playing | Phase::Paused) {
            session.opening.take().unwrap_or(0)
        } else {
            0
        };
        for &receipt in receipts {
            let command = receipt.command();
            if let Some(t) = &mut session.transition
                && t.command == command
            {
                match receipt {
                    Receipt::Applied(_) => t.applied = true,
                    Receipt::Rejected(_) => session.transition = None,
                }
            }
            if let Some(at) = session.user.iter().position(|entry| entry.0 == command) {
                let (_, order) = session.user.swap_remove(at);
                if matches!(receipt, Receipt::Applied(_)) {
                    rank = rank.max(order);
                }
            }
            if let Some(pause) = &mut session.pause
                && pause.command == command
            {
                if matches!(receipt, Receipt::Rejected(_)) {
                    session.pause = None;
                } else {
                    pause.applied = true;
                }
            }
        }
        let mut returned = None;
        let settled = session
            .transition
            .as_ref()
            .is_some_and(|t| t.applied && t.destination == phase);
        if settled && phase == Phase::Playing {
            // The interruption kept this queue's earlier order. Returning
            // must not outrank a newer explicit command in another window.
            rank = rank.max(session.rank);
        }
        if phase == Phase::Ended || settled {
            session.transition = None;
        }
        if let Some(pause) = &mut session.pause {
            if phase == Phase::Paused && pause.applied {
                pause.confirmed = true;
                if pause.returned {
                    returned = Some(pause.command);
                    session.pause = None;
                }
            } else if pause.confirmed || !matches!(phase, Phase::Playing | Phase::Paused) {
                session.pause = None;
            }
        }
        session.rank = session.rank.max(rank);
        if rank > 0 && matches!(phase, Phase::Playing | Phase::Paused) {
            // Compare against the live owner. A retired attachment's order
            // must not prevent a resumed queue or its next item regaining
            // control from a less recent fallback.
            let current = self.target.and_then(|id| self.session(id));
            if current.is_none_or(|s| s.rank <= rank) {
                self.bind(Some(id));
            }
        } else if self.target.is_none() || (self.target == Some(id) && phase == Phase::Ended) {
            self.bind(self.latest_playing(|_| true));
        }
        returned
    }

    pub fn interruptible(&self) -> Option<LoadId> {
        self.session(self.target?)
            .filter(|s| {
                s.phase == Phase::Playing
                    && s.user.is_empty()
                    && s.pause.is_none()
                    && s.transition.is_none()
            })
            .map(|s| s.id)
    }

    pub fn transitioning(&self, id: LoadId) -> bool {
        self.session(id)
            .is_some_and(|s| s.transition.is_some() || s.pause.is_some())
    }

    /// Exclusive playback supersedes a temporary return.
    pub fn exclude(&mut self, id: LoadId) -> bool {
        let slot = self.slot(id);
        if let Some(p) = slot.pause.take() {
            if !p.confirmed {
                slot.transition = Some(Transition {
                    command: p.command,
                    destination: Phase::Paused,
                    applied: p.applied,
                });
            }
            return false;
        }
        slot.transition.is_none()
            && !slot
                .user
                .iter()
                .any(|(c, _)| matches!(c.action(), Action::Toggle | Action::Replay))
    }

    fn start_transition(&mut self, command: Command, destination: Phase) {
        self.slot(command.id()).transition = Some(Transition {
            command,
            destination,
            applied: false,
        });
    }

    pub fn excluded(&mut self, command: Command) {
        self.start_transition(command, Phase::Paused);
    }

    pub fn resuming(&mut self, command: Command) {
        self.start_transition(command, Phase::Playing);
    }

    /// Record the exact automatic pause only after a successful enqueue.
    pub fn interrupt(&mut self, command: Command) -> bool {
        (self.interruptible() == Some(command.id()) && command.action() == Action::Toggle) && {
            self.slot(command.id()).pause = Some(Interruption {
                command,
                applied: false,
                confirmed: false,
                returned: false,
            });
            true
        }
    }

    pub fn pause_state(&self, command: Command) -> PauseState {
        match self
            .sessions
            .iter()
            .find_map(|s| s.pause.as_ref().filter(|p| p.command == command))
        {
            Some(p) if p.confirmed => PauseState::Confirmed,
            Some(_) => PauseState::Waiting,
            None => PauseState::Invalid,
        }
    }

    pub fn abandon(&mut self, command: Command) {
        if self.pause_state(command) != PauseState::Invalid {
            self.exclude(command.id());
        }
    }

    /// A return may precede the backend reply. Consume the permission once,
    /// and never generate a blind toggle against an unconfirmed media clock.
    pub fn resume(&mut self, command: Command) -> bool {
        let Some(s) = self.session_mut(command.id()) else {
            return false;
        };
        let Some(p) = s.pause.as_mut().filter(|p| p.command == command) else {
            return false;
        };
        if p.confirmed {
            s.pause = None;
            s.phase == Phase::Paused
        } else {
            p.returned = true;
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Player, State};
    fn active(t: &mut TransportTargets) -> (Player, LoadId) {
        let mut c = Player::default();
        let request = c.open("music.wav".into()).unwrap();
        let id = request.id();
        assert!(c.observe(id, State::default()));
        t.selected(&request);
        t.observe(id, Phase::Playing, &[]);
        (c, id)
    }

    #[test]
    fn deferred_input_expires_even_if_the_same_player_wins_again() {
        let mut t = TransportTargets::default();
        let (a, first) = active(&mut t);
        let capture = t.selection();
        let (_, other) = active(&mut t);
        t.retire(other);
        assert_eq!(t.target(), Some(first));
        assert_ne!(t.selection(), capture);
        let fresh = t.selection();
        let cmd = a.command(Action::Toggle).unwrap();
        t.submitted(cmd);
        assert_ne!(t.selection(), fresh);
        assert_eq!(t.target(), Some(first));
    }

    #[test]
    fn same_queue_advances_without_stealing_the_more_recent_windows_control() {
        let mut t = TransportTargets::default();
        let (mut a, first) = active(&mut t);
        let old = a.command(Action::Toggle).unwrap();
        t.submitted(old);
        let next = a.open("next.wav".into()).unwrap().id();
        t.advance(Some(first), next);
        t.observe(next, Phase::Playing, &[]);
        assert_eq!(t.target(), Some(next));
        let (_, b) = active(&mut t);
        let third = a.open("third.wav".into()).unwrap().id();
        t.advance(Some(next), third);
        t.observe(third, Phase::Playing, &[]);
        t.observe(first, Phase::Playing, &[Receipt::Applied(old)]);
        assert_eq!(t.target(), Some(b));
        t.retire(b);
        assert_eq!(t.target(), Some(third));
    }

    #[test]
    fn exclusive_start_honors_the_last_choice_even_after_a_slow_load_or_queue_advance() {
        let mut t = TransportTargets::default();
        let mut slow = Player::default();
        let first = slow.open("slow.wav".into()).unwrap();
        let a = first.id();
        t.selected(&first);
        let (quick, b) = active(&mut t);
        assert_eq!(t.exclusive_owner(a, |_| true), None);
        t.observe(a, Phase::Playing, &[]);
        assert_eq!(t.exclusive_owner(a, |_| true), Some(b));
        assert_eq!(t.exclusive_owner(b, |_| true), Some(b));
        assert_eq!(t.exclusive_owner(a, |id| id != b), Some(a));
        assert_eq!(t.exclusive_owner(a, |id| id != a), None);

        let pause = quick.command(Action::Toggle).unwrap();
        t.submitted(pause);
        t.observe(b, Phase::Paused, &[Receipt::Applied(pause)]);
        assert_eq!(t.exclusive_owner(b, |_| true), None);
        assert_eq!(t.exclusive_owner(a, |_| true), Some(b));
        let next = slow.open("next.wav".into()).unwrap().id();
        t.advance(Some(a), next);
        t.observe(next, Phase::Playing, &[]);
        assert_eq!(t.exclusive_owner(a, |_| true), None);
        assert_eq!(t.exclusive_owner(next, |_| true), Some(b));
        assert_eq!(t.target(), Some(b));
        t.retire(b);
        assert_eq!(t.exclusive_owner(next, |_| true), Some(next));
        assert_eq!(t.target(), Some(next));
    }

    #[test]
    fn automatic_playback_needs_a_user_command_before_it_can_own_media_keys() {
        let mut t = TransportTargets::default();
        let mut c = Player::default();
        let request = c.open("music.wav".into()).unwrap();
        let id = request.id();
        assert!(c.observe(id, State::default()));
        t.advance(None, id);
        t.observe(id, Phase::Playing, &[]);
        assert_eq!(t.target(), None);
        let action = c.command(Action::Toggle).unwrap();
        t.submitted(action);
        t.observe(id, Phase::Paused, &[Receipt::Applied(action)]);
        assert!(!t.transitioning(id));
        assert_eq!(t.target(), Some(id));
    }

    #[test]
    fn reading_does_not_claim_control_and_failed_or_late_commands_do_not_win() {
        let mut t = TransportTargets::default();
        let (a, id) = active(&mut t);
        let old = a.command(Action::Toggle).unwrap();
        t.submitted(old);
        let (b, other) = active(&mut t);
        t.observe(id, Phase::Paused, &[Receipt::Applied(old)]);
        assert_eq!(t.target(), Some(other));
        let failed = a.command(Action::Toggle).unwrap();
        t.submitted(failed);
        t.observe(id, Phase::Paused, &[Receipt::Rejected(failed)]);
        assert_eq!(t.target(), Some(other));
        let pause = b.command(Action::Toggle).unwrap();
        t.submitted(pause);
        t.observe(other, Phase::Paused, &[Receipt::Applied(pause)]);
        assert_eq!(t.target(), Some(other));
        assert_eq!(t.interruptible(), None);
        t.retire(other);
        assert_eq!(t.target(), None);
        t.observe(other, Phase::Playing, &[Receipt::Applied(pause)]);
        assert_eq!(t.target(), None);
    }

    #[test]
    fn return_before_reply_waits_for_both_clock_and_matching_command() {
        let mut t = TransportTargets::default();
        let (a, id) = active(&mut t);
        let cmd = a.command(Action::Toggle).unwrap();
        assert!(t.interrupt(cmd));
        assert!(!t.resume(cmd));
        let equal_action = a.command(Action::Toggle).unwrap();
        assert_eq!(
            t.observe(id, Phase::Paused, &[Receipt::Applied(equal_action)]),
            None
        );
        assert_eq!(t.pause_state(cmd), PauseState::Waiting);
        assert_eq!(
            t.observe(id, Phase::Playing, &[Receipt::Applied(cmd)]),
            None
        );
        assert_eq!(t.observe(id, Phase::Paused, &[]), Some(cmd));
        assert_eq!(t.observe(id, Phase::Paused, &[]), None);
        assert!(!t.resume(cmd));
    }

    #[test]
    fn direct_return_only_resumes_the_original_unchanged_source_once() {
        for change in 0..6 {
            let mut t = TransportTargets::default();
            let (a, id) = active(&mut t);
            let pause = a.command(Action::Toggle).unwrap();
            assert!(t.interrupt(pause));
            t.observe(id, Phase::Paused, &[Receipt::Applied(pause)]);
            assert_eq!(t.pause_state(pause), PauseState::Confirmed);
            let (_, clip) = active(&mut t);
            match change {
                1 => t.submitted(a.command(Action::Toggle).unwrap()),
                2 => t.abandon(pause),
                3 => t.retire(id),
                4 => {
                    t.observe(id, Phase::Playing, &[]);
                }
                5 => {
                    t.observe(id, Phase::Ended, &[]);
                }
                _ => {}
            }
            t.retire(clip);
            assert_eq!(t.resume(pause), change == 0);
            assert!(!t.resume(pause));
        }
    }

    #[test]
    fn explicit_exclusion_never_toggles_twice_or_restores_an_interrupted_source() {
        let mut t = TransportTargets::default();
        let (a, id) = active(&mut t);
        let cmd = a.command(Action::Toggle).unwrap();
        assert!(t.interrupt(cmd));
        assert!(!t.exclude(id));
        assert!(!t.exclude(id));
        t.observe(id, Phase::Playing, &[Receipt::Applied(cmd)]);
        assert!(!t.exclude(id));
        t.observe(id, Phase::Paused, &[]);
        assert!(!t.resume(cmd));
        t.observe(id, Phase::Playing, &[]);
        let user = a.command(Action::Toggle).unwrap();
        t.submitted(user);
        assert!(!t.exclude(id));
        t.observe(id, Phase::Playing, &[Receipt::Rejected(user)]);
        assert!(t.exclude(id));
        t.excluded(a.command(Action::Toggle).unwrap());
        assert!(!t.exclude(id));
    }

    #[test]
    fn an_old_return_already_resuming_blocks_another_temporary_pause() {
        let mut t = TransportTargets::default();
        let (a, id) = active(&mut t);
        let pause = a.command(Action::Toggle).unwrap();
        assert!(t.interrupt(pause));
        t.observe(id, Phase::Paused, &[Receipt::Applied(pause)]);
        assert!(t.transitioning(id));
        assert!(t.resume(pause));
        let restore = a.command(Action::Toggle).unwrap();
        t.resuming(restore);
        t.observe(id, Phase::Paused, &[Receipt::Applied(restore)]);
        assert!(t.transitioning(id));
        t.observe(id, Phase::Playing, &[]);
        assert!(!t.transitioning(id));
        assert_eq!(t.interruptible(), Some(id));
    }

    #[test]
    fn a_second_automatic_pause_must_wait_for_the_users_clock_to_move() {
        let mut t = TransportTargets::default();
        let (a, id) = active(&mut t);
        let user = a.command(Action::Toggle).unwrap();
        t.submitted(user);
        t.observe(id, Phase::Playing, &[Receipt::Applied(user)]);
        assert_eq!(t.interruptible(), None);
        assert!(!t.exclude(id));
        t.observe(id, Phase::Paused, &[]);
        t.observe(id, Phase::Playing, &[]);
        assert_eq!(t.interruptible(), Some(id));
    }

    #[test]
    fn rejected_pause_and_stale_load_never_resume_a_reopened_track() {
        let mut t = TransportTargets::default();
        let (a, id) = active(&mut t);
        let pause = a.command(Action::Toggle).unwrap();
        assert!(t.interrupt(pause));
        t.observe(id, Phase::Paused, &[Receipt::Rejected(pause)]);
        assert!(!t.resume(pause));
        t.retire(id);
        let (_, next) = active(&mut t);
        let (_, newer) = active(&mut t);
        t.retire(newer);
        assert_eq!(t.target(), Some(next));
        assert_eq!(
            t.observe(id, Phase::Playing, &[Receipt::Applied(pause)]),
            None
        );
        assert_eq!(t.target(), Some(next));
    }
}
