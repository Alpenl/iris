//! Following a link into a file. Opening another file takes several steps,
//! and anything the user opens meanwhile wins over the jump.
use crate::ui::notes::{Place, Spot};
use iris_app::{LoadId, resume::MediaKey};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// The file on disk is compared with the library entry.
    Checking {
        ticket: u64,
        inputs: u64,
        showing: Option<LoadId>,
    },
    /// Handed to the inputs under this revision, not yet loading.
    Opening {
        inputs: u64,
    },
    Loading(LoadId),
}

struct Pending {
    place: Place,
    spot: Spot,
    paused: bool,
    stage: Stage,
}

#[derive(Default)]
pub(super) struct Jump {
    pending: Option<Pending>,
    tickets: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Landing {
    Seek(Duration),
    Mark(f32, f32),
    Stay,
    /// The note names a moment after the end.
    Beyond,
    /// Another file now stands where the note expected its own.
    Changed,
}

pub(super) struct Arrival {
    pub place: Place,
    pub landing: Landing,
    pub paused: bool,
}

pub(super) fn landing(spot: Spot, duration: Option<Duration>, still: bool) -> Landing {
    match spot {
        Spot::Time(at) if !still => {
            if duration.is_some_and(|end| at <= end) {
                Landing::Seek(at)
            } else {
                Landing::Beyond
            }
        }
        Spot::Point(x, y) if still => Landing::Mark(x, y),
        Spot::Start | Spot::Time(_) | Spot::Point(..) => Landing::Stay,
    }
}

impl Jump {
    pub fn start(
        &mut self,
        place: Place,
        spot: Spot,
        paused: bool,
        inputs: u64,
        showing: Option<LoadId>,
    ) -> u64 {
        self.tickets += 1;
        self.pending = Some(Pending {
            place,
            spot,
            paused,
            stage: Stage::Checking {
                ticket: self.tickets,
                inputs,
                showing,
            },
        });
        self.tickets
    }

    pub fn cancel(&mut self) {
        self.pending = None;
    }

    /// Whether the check that just finished may go on to open the file.
    pub fn checked(&mut self, ticket: u64, inputs: u64, showing: Option<LoadId>) -> bool {
        let stage = self.pending.as_ref().map(|jump| jump.stage);
        if !matches!(stage, Some(Stage::Checking { ticket: own, .. }) if own == ticket) {
            return false;
        }
        let live = stage
            == Some(Stage::Checking {
                ticket,
                inputs,
                showing,
            });
        if !live {
            self.pending = None;
        }
        live
    }

    pub fn opening(&mut self, inputs: u64) {
        if let Some(jump) = &mut self.pending {
            jump.stage = Stage::Opening { inputs };
        }
    }

    /// A load begins. Accepting our own files raises the revision by one;
    /// the same revision means the queue moved on while ours are still read.
    pub fn loading(&mut self, inputs: u64, load: LoadId) {
        let Some(jump) = &mut self.pending else {
            return;
        };
        match jump.stage {
            Stage::Opening { inputs: own } if inputs == own => {}
            Stage::Opening { inputs: own } if inputs == own + 1 => {
                jump.stage = Stage::Loading(load);
            }
            _ => self.pending = None,
        }
    }

    pub fn failed(&mut self, load: LoadId) {
        if self
            .pending
            .as_ref()
            .is_some_and(|jump| jump.stage == Stage::Loading(load))
        {
            self.pending = None;
        }
    }

    pub fn awaits(&self, load: LoadId) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|jump| jump.stage == Stage::Loading(load))
    }

    /// The load is ready. A timed file has to know its length first.
    /// `key` is `None` when this window keeps no record of what it opened;
    /// the check before opening then stands alone.
    pub fn arrive(
        &mut self,
        load: LoadId,
        key: Option<MediaKey>,
        duration: Option<Duration>,
        still: bool,
    ) -> Option<Arrival> {
        if !self.awaits(load) || (!still && duration.is_none()) {
            return None;
        }
        let jump = self.pending.take()?;
        let landing = if key.is_some_and(|key| key != jump.place.key) {
            Landing::Changed
        } else {
            landing(jump.spot, duration, still)
        };
        Some(Arrival {
            place: jump.place,
            landing,
            paused: jump.paused,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::notes::Kind;
    use iris_app::{Player, resume::ProfileId};

    fn key(name: &str) -> MediaKey {
        MediaKey::loose(ProfileId(7), name, 1, 1)
    }

    fn place(name: &str) -> Place {
        Place {
            key: key(name),
            title: name.into(),
            path: Some(format!("/{name}").into()),
            kind: Kind::Video,
        }
    }

    fn loads() -> [LoadId; 2] {
        let mut player = Player::default();
        ["/a.mp4", "/b.mp4"].map(|path| player.open(path.into()).unwrap().id())
    }

    const AT: Duration = Duration::from_secs(60);
    const LONG: Option<Duration> = Some(Duration::from_secs(600));

    fn opened(jump: &mut Jump, load: LoadId) {
        let ticket = jump.start(place("a"), Spot::Time(AT), true, 4, None);
        assert!(jump.checked(ticket, 4, None));
        jump.opening(5);
        jump.loading(6, load);
    }

    #[test]
    fn another_file_is_sought_once_its_length_is_known() {
        let [load, _] = loads();
        let mut jump = Jump::default();
        opened(&mut jump, load);
        assert!(jump.arrive(load, Some(key("a")), None, false).is_none());
        let there = jump.arrive(load, Some(key("a")), LONG, false).unwrap();
        assert_eq!(there.landing, Landing::Seek(AT));
        assert!(there.paused);
        assert!(jump.arrive(load, Some(key("a")), LONG, false).is_none());
    }

    #[test]
    fn whatever_the_user_opens_meanwhile_wins() {
        let [ours, other] = loads();
        // Before the check is done.
        let mut jump = Jump::default();
        let ticket = jump.start(place("a"), Spot::Start, false, 4, None);
        assert!(!jump.checked(ticket, 4, Some(other)));
        // A second link replaces the first, whose check may still finish.
        let first = jump.start(place("a"), Spot::Start, false, 4, None);
        let second = jump.start(place("b"), Spot::Start, false, 4, None);
        assert!(!jump.checked(first, 4, None));
        assert!(jump.checked(second, 4, None));
        // While the paths are read.
        jump.opening(5);
        jump.loading(7, other);
        assert!(!jump.awaits(other));
        // While it loads.
        opened(&mut jump, ours);
        jump.loading(8, other);
        assert!(jump.arrive(ours, Some(key("a")), LONG, false).is_none());
        assert!(jump.arrive(other, Some(key("b")), LONG, false).is_none());
    }

    #[test]
    fn the_queue_moving_on_does_not_drop_the_jump() {
        let [ours, next] = loads();
        let mut jump = Jump::default();
        let ticket = jump.start(place("a"), Spot::Time(AT), false, 4, None);
        assert!(jump.checked(ticket, 4, None));
        jump.opening(5);
        jump.loading(5, next);
        jump.loading(6, ours);
        assert!(jump.awaits(ours));
    }

    #[test]
    fn a_replaced_file_or_a_failed_load_never_seeks() {
        let [load, _] = loads();
        let mut jump = Jump::default();
        opened(&mut jump, load);
        let there = jump.arrive(load, Some(key("b")), LONG, false).unwrap();
        assert_eq!(there.landing, Landing::Changed);
        opened(&mut jump, load);
        jump.failed(load);
        assert!(jump.arrive(load, Some(key("a")), LONG, false).is_none());
    }

    #[test]
    fn a_moment_after_the_end_is_refused() {
        assert_eq!(landing(Spot::Time(AT), Some(AT), false), Landing::Seek(AT));
        let short = Some(Duration::from_secs(59));
        assert_eq!(landing(Spot::Time(AT), short, false), Landing::Beyond);
        assert_eq!(landing(Spot::Time(AT), None, false), Landing::Beyond);
        assert_eq!(
            landing(Spot::Point(0.2, 0.4), None, true),
            Landing::Mark(0.2, 0.4)
        );
    }
}
