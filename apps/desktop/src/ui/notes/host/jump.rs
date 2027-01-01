//! Following a link into a file. Whatever the user opens meanwhile wins.
use crate::ui::notes::{Place, Spot};
use iris_app::{LoadId, resume::MediaKey};
use iris_base::rt::CancelToken;
use std::time::Duration;

struct CancelOnDrop(CancelToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

enum Stage {
    Checking(u64, u64, Option<LoadId>, #[expect(dead_code)] CancelOnDrop),
    Opening(u64),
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
    Beyond,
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
        Spot::Point(x, y) if still && x.is_finite() && y.is_finite() => {
            Landing::Mark(x.clamp(0., 1.), y.clamp(0., 1.))
        }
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
    ) -> (u64, CancelToken) {
        self.tickets += 1;
        let cancel = CancelToken::new();
        self.pending = Some(Pending {
            place,
            spot,
            paused,
            stage: Stage::Checking(self.tickets, inputs, showing, CancelOnDrop(cancel.clone())),
        });
        (self.tickets, cancel)
    }

    pub fn cancel(&mut self) {
        self.pending = None;
    }

    pub fn checked(&mut self, ticket: u64, inputs: u64, showing: Option<LoadId>) -> bool {
        let Some(Stage::Checking(t, i, s, _)) = self.pending.as_ref().map(|j| &j.stage) else {
            return false;
        };
        if *t != ticket {
            return false;
        }
        let live = *i == inputs && *s == showing;
        if !live {
            self.pending = None;
        }
        live
    }

    pub fn opening(&mut self, inputs: u64) {
        if let Some(jump) = &mut self.pending {
            jump.stage = Stage::Opening(inputs);
        }
    }

    pub fn loading(&mut self, inputs: u64, load: LoadId) {
        let Some(jump) = &mut self.pending else {
            return;
        };
        match jump.stage {
            Stage::Opening(own) if inputs == own => {}
            Stage::Opening(own) if inputs == own + 1 => jump.stage = Stage::Loading(load),
            _ => self.pending = None,
        }
    }

    pub fn failed(&mut self, load: LoadId) {
        if self.awaits(load) {
            self.pending = None;
        }
    }

    pub fn awaits(&self, load: LoadId) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|j| matches!(j.stage, Stage::Loading(l) if l == load))
    }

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
        let landing = if key.is_some_and(|k| k != jump.place.key) {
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
        MediaKey::loose(ProfileId(7), name, [1; 32])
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
        let (ticket, _) = jump.start(place("a"), Spot::Time(AT), true, 4, None);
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
        let mut jump = Jump::default();
        let (ticket, token) = jump.start(place("a"), Spot::Start, false, 4, None);
        assert!(!token.is_cancelled());
        assert!(!jump.checked(ticket, 4, Some(other)));
        assert!(token.is_cancelled());
        let (first, first_token) = jump.start(place("a"), Spot::Start, false, 4, None);
        let (second, second_token) = jump.start(place("b"), Spot::Start, false, 4, None);
        assert!(first_token.is_cancelled());
        assert!(!second_token.is_cancelled());
        assert!(!jump.checked(first, 4, None));
        assert!(jump.checked(second, 4, None));
        jump.opening(5);
        jump.loading(7, other);
        assert!(!jump.awaits(other));
        opened(&mut jump, ours);
        jump.loading(8, other);
        assert!(jump.arrive(ours, Some(key("a")), LONG, false).is_none());
        assert!(jump.arrive(other, Some(key("b")), LONG, false).is_none());
    }

    #[test]
    fn the_queue_moving_on_does_not_drop_the_jump() {
        let [ours, next] = loads();
        let mut jump = Jump::default();
        let (ticket, _) = jump.start(place("a"), Spot::Time(AT), false, 4, None);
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
        for (spot, dur, still, want) in [
            (Spot::Time(AT), Some(AT), false, Landing::Seek(AT)),
            (
                Spot::Time(AT),
                Some(Duration::from_secs(59)),
                false,
                Landing::Beyond,
            ),
            (Spot::Time(AT), None, false, Landing::Beyond),
            (Spot::Point(0.2, 0.4), None, true, Landing::Mark(0.2, 0.4)),
            (Spot::Point(f32::NAN, 0.4), None, true, Landing::Stay),
            (Spot::Point(-0.5, 1.5), None, true, Landing::Mark(0., 1.)),
        ] {
            assert_eq!(landing(spot, dur, still), want);
        }
    }
}
