//! Unordered resume positions stay separate until the player acknowledges
//! a particular reviewed seek. The palette never owns the write authority.
use super::{Flight, Intent, Owner, Player, Row, Target, Tracking, Weak};
use iris_app::{Action, resume::Progress};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Choice {
    target: Target,
    position: Duration,
    duration: Duration,
}

impl Choice {
    pub(crate) fn position(self) -> Duration {
        self.position
    }

    pub(crate) fn label(self, english: bool) -> String {
        let seconds = self.position.as_secs();
        let name = if english {
            "Use resume position"
        } else {
            "选择续播位置"
        };
        let nanos = self.position.subsec_nanos();
        let fraction = if nanos.is_multiple_of(1_000_000) {
            format!("{:03}", self.position.subsec_millis())
        } else {
            format!("{nanos:09}")
        };
        format!(
            "{name} · {:02}:{:02}:{:02}.{fraction}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60,
        )
    }
}

/// Require the same coordinator and the full set shown during review,
/// including coverage. A media key alone cannot identify a fresh session.
pub(crate) struct Resolution {
    row: Weak<Row>,
    choice: Choice,
    options: Vec<Progress>,
}

impl Resolution {
    pub(crate) fn choice(&self) -> Choice {
        self.choice
    }

    pub(crate) fn positions(&self) -> impl Iterator<Item = Choice> + '_ {
        self.options.iter().map(|p| Choice {
            position: p.position,
            ..self.choice
        })
    }
}

impl Tracking {
    pub(crate) fn has_candidates(&self) -> bool {
        self.row.resume.borrow().candidates().len() > 1
    }

    pub(crate) fn resume_choices(&self, player: &Player, target: Target) -> Vec<Choice> {
        if !self.recording(player, target) || !self.pending.is_empty() || self.confirmed.is_some() {
            return Vec::new();
        }
        let state = player.state();
        let resume = self.row.resume.borrow();
        let options = resume.candidates();
        // Never throw away an entry from another time base by resolving
        // only the subset that happens to match this decoder.
        if state.still_image
            || options.len() < 2
            || options.iter().any(|p| Some(p.duration) != state.duration)
        {
            return Vec::new();
        }
        let mut choices = Vec::new();
        for option in options {
            let choice = Choice {
                target,
                position: option.position,
                duration: option.duration,
            };
            if !choices.contains(&choice) {
                choices.push(choice);
            }
        }
        choices
    }

    pub(crate) fn review_choice(
        &self,
        player: &Player,
        target: Target,
        choice: Choice,
    ) -> Option<Resolution> {
        self.resume_choices(player, target)
            .contains(&choice)
            .then(|| Resolution {
                row: std::rc::Rc::downgrade(&self.row),
                choice,
                options: self.row.resume.borrow().candidates().to_vec(),
            })
    }

    pub(crate) fn accepts_resolution(
        &self,
        player: &Player,
        target: Target,
        review: &Resolution,
    ) -> bool {
        self.recording(player, target)
            && review.choice.target == target
            && player.state().duration == Some(review.choice.duration)
            && !player.state().still_image
            && Weak::ptr_eq(&std::rc::Rc::downgrade(&self.row), &review.row)
            && self.row.resume.borrow().candidates() == review.options.as_slice()
    }

    /// The caller checked an empty queue just before Desktop::perform. Only
    /// tag the one command that actually passed through the normal media path.
    pub(crate) fn bind_resolution(
        &mut self,
        player: &Player,
        target: Target,
        review: Resolution,
    ) -> bool {
        if !self.accepts_resolution(player, target, &review) {
            return false;
        }
        let [(command, Flight::User(request), None)] = self.pending.as_mut_slice() else {
            return false;
        };
        if request.resolution.is_some() || command.action() != Action::Seek(review.choice.position)
        {
            return false;
        }
        request.resolution = Some(review);
        true
    }

    pub(super) fn resolve_landing(
        &self,
        player: &Player,
        target: Target,
        intent: Intent,
        review: Resolution,
    ) -> Option<Owner> {
        if !self.accepts_resolution(player, target, &review) {
            return None;
        }
        let selected = review
            .options
            .into_iter()
            .find(|p| p.position == review.choice.position)?;
        self.row
            .resume
            .borrow_mut()
            .resolve(player, target, intent, selected)
    }
}
