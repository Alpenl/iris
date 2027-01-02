//! Following a link into a file. Whatever the user opens meanwhile wins.
use crate::ui::notes::{Place, Spot};
use iris_app::{LoadId, resume::MediaKey};
use iris_base::{fs_util::FileStamp, rt::CancelToken};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

struct CancelOnDrop(CancelToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

enum Stage {
    Checking(u64, u64, Option<LoadId>, #[expect(dead_code)] CancelOnDrop),
    Opening(u64, FileStamp),
    Loading(LoadId, FileStamp),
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
    pub landing: Landing,
    pub paused: bool,
}

/// Checked on the worker after preparing the input batch. Both the path and
/// the file version must still identify the user's original selection.
#[derive(PartialEq, Eq)]
pub(in crate::ui) struct Source {
    path: PathBuf,
    pub key: MediaKey,
    pub stamp: FileStamp,
}

impl Source {
    pub fn matches(&self, path: &Path) -> bool {
        self.path == path && crate::library::matches_file(path, self.stamp)
    }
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

    pub fn opening(&mut self, inputs: u64, stamp: FileStamp) {
        if let Some(jump) = &mut self.pending {
            jump.stage = Stage::Opening(inputs, stamp);
        }
    }

    pub fn loading(&mut self, inputs: u64, load: LoadId) {
        let Some(jump) = &mut self.pending else {
            return;
        };
        match jump.stage {
            Stage::Opening(own, _) if inputs == own => {}
            Stage::Opening(own, stamp) if inputs == own + 1 => {
                jump.stage = Stage::Loading(load, stamp)
            }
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
            .is_some_and(|j| matches!(j.stage, Stage::Loading(l, _) if l == load))
    }

    pub fn source(&self, load: LoadId) -> Option<Source> {
        let jump = self.pending.as_ref()?;
        let Stage::Loading(current, stamp) = jump.stage else {
            return None;
        };
        if current != load {
            return None;
        }
        Some(Source {
            path: jump.place.path.clone()?,
            key: jump.place.key,
            stamp,
        })
    }

    pub fn arrive(
        &mut self,
        load: LoadId,
        key: Option<MediaKey>,
        duration: Option<Duration>,
        still: bool,
    ) -> Option<Arrival> {
        if !self.awaits(load) {
            return None;
        }
        let jump = self.pending.as_ref()?;
        let landing = if key != Some(jump.place.key) {
            Landing::Changed
        } else if !still && duration.is_none() {
            return None;
        } else {
            landing(jump.spot, duration, still)
        };
        let paused = jump.paused;
        self.pending = None;
        Some(Arrival { landing, paused })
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

    fn version() -> FileStamp {
        let file = tempfile::NamedTempFile::new().unwrap();
        FileStamp::follow(file.path()).unwrap()
    }

    fn opened(jump: &mut Jump, load: LoadId) {
        let (ticket, _) = jump.start(place("a"), Spot::Time(AT), true, 4, None);
        assert!(jump.checked(ticket, 4, None));
        jump.opening(5, version());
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
        jump.opening(5, version());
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
        jump.opening(5, version());
        jump.loading(5, next);
        jump.loading(6, ours);
        assert!(jump.awaits(ours));
    }

    #[test]
    fn the_checked_note_file_cannot_be_swapped_during_input_preparation() {
        use crate::{library, profile::ProfileWorker};
        use futures::executor::block_on;
        use iris_data::ProfileMode;
        use std::fs;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("同名.mp4");
        let alternate = root.join("另一份.mp4");
        fs::write(&path, b"take A").unwrap();
        fs::write(&alternate, b"take B").unwrap();
        let time = fs::metadata(&path).unwrap().modified().unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&alternate)
            .unwrap()
            .set_modified(time)
            .unwrap();
        let [current, other] = loads();
        let mut jump = Jump::default();
        let mut target = place("a");
        target.path = Some(path.clone());
        let worker = block_on(ProfileWorker::start(root.clone(), ProfileMode::Normal)).unwrap();
        let client = worker.client();
        let open = library::open_stamp(&path).unwrap();
        let key = block_on(library::add(
            &client,
            path.clone(),
            open,
            CancelToken::new(),
        ))
        .unwrap();
        assert!(!key.is_loose());
        target.key = key;
        let (ticket, token) = jump.start(target, Spot::Time(AT), false, 4, None);
        let (_, matched, stamp) = block_on(library::resolve_file(&client, path.clone(), token))
            .unwrap()
            .unwrap();
        assert_eq!(matched, key);
        let batch = library::verified_batch(path.clone(), stamp).unwrap();
        assert_eq!(batch.items().len(), 1);
        assert_eq!(batch.items()[0].path(), Some(path.as_path()));
        assert!(jump.checked(ticket, 4, None));
        jump.opening(5, stamp);
        jump.loading(6, current);
        assert!(jump.source(other).is_none());
        let source = jump.source(current).unwrap();
        assert_eq!((source.key, source.stamp), (key, stamp));
        assert!(source.matches(&path));
        assert!(!source.matches(&alternate));
        fs::rename(&path, root.join("原文件.mp4")).unwrap();
        fs::rename(&alternate, &path).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), time);
        assert!(crate::startup::recheck_media(&path));
        assert!(!source.matches(&path));
        assert!(library::verified_batch(path.clone(), stamp).is_none());
        fs::rename(&path, &alternate).unwrap();
        fs::create_dir(&path).unwrap();
        fs::write(path.join("未经选择.mp4"), b"take C").unwrap();
        assert!(library::verified_batch(path.clone(), stamp).is_none());
        assert!(!source.matches(&path));
        jump.failed(current);
        assert!(jump.source(current).is_none());
        assert!(jump.arrive(current, Some(key), LONG, false).is_none());
        worker.shutdown().unwrap();
    }

    #[test]
    fn a_jump_without_a_verified_target_never_borrows_the_note_identity() {
        let [load, _] = loads();
        let mut jump = Jump::default();
        opened(&mut jump, load);
        assert_eq!(
            jump.arrive(load, None, LONG, false).unwrap().landing,
            Landing::Changed
        );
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
