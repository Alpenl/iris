//! Browsing can replace the visible rows without replacing playback.
use iris_app::{
    LocalBatch, OpenIntent, OpenRequest, Phase, Player, file_intent,
    playlist::{PlaylistRequest, SourceBrowser, SourceRow},
    resume::{MediaKey, ProfileId},
};
use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

/// The index may confirm a grant. It cannot supply a path on its own.
struct Directory {
    browser: SourceBrowser,
    session: u64,
    paths: Vec<PathBuf>,
}

impl Directory {
    fn new(
        batch: &LocalBatch,
        keys: Vec<Option<MediaKey>>,
        profile: ProfileId,
        session: u64,
    ) -> Option<Self> {
        let (directory, files) = batch.items().split_first()?;
        if !matches!(
            directory.intent(),
            OpenIntent::Directory { truncated: false }
        ) || batch.start_row().is_some()
            || keys.len() != batch.items().len()
            || keys[0].is_some()
        {
            return None;
        }
        let parent = directory.path()?;
        let paths = files
            .iter()
            .map(|item| {
                let path = item.path()?;
                (item.intent().can_play() && path.is_absolute() && path.parent() == Some(parent))
                    .then(|| path.to_owned())
            })
            .collect::<Option<_>>()?;
        let media = keys.into_iter().skip(1).collect::<Option<Vec<_>>>()?;
        let browser = SourceBrowser::new(profile, media).ok()?;
        Some(Self {
            browser,
            session,
            paths,
        })
    }
}

#[derive(Default)]
pub(super) struct Navigation {
    pub batch: LocalBatch,
    pub row: usize,
    album: Option<PathBuf>,
    // Browsing another directory must not replace the playing queue.
    directory: Option<Rc<Directory>>,
    active: Option<Rc<Directory>>,
}

impl Navigation {
    pub fn accept(&mut self, batch: LocalBatch, player: &mut Player) -> Option<OpenRequest> {
        self.directory = None;
        self.row = batch.start_row().unwrap_or_default();
        self.batch = batch;
        let request = player.open_batch(&self.batch, self.batch.start_row()?)?;
        self.active = None;
        self.album = None;
        Some(request)
    }

    pub fn accept_library(
        &mut self,
        batch: LocalBatch,
        keys: Vec<Option<MediaKey>>,
        profile: ProfileId,
        session: u64,
    ) -> bool {
        let Some(directory) = Directory::new(&batch, keys, profile, session) else {
            return false;
        };
        self.directory = Some(Rc::new(directory));
        self.row = 0;
        self.batch = batch;
        true
    }

    pub fn source(&self) -> Option<&SourceBrowser> {
        Some(&self.directory.as_ref()?.browser)
    }

    pub fn recovery_source(&self, session: u64, profile: ProfileId) -> Option<&SourceBrowser> {
        let directory = self.directory.as_ref()?;
        let active = self.active.as_ref()?;
        (Rc::ptr_eq(directory, active)
            && directory.session == session
            && directory.browser.profile() == profile)
            .then_some(&directory.browser)
    }

    pub fn source_path(
        &self,
        session: u64,
        profile: ProfileId,
        source_row: usize,
    ) -> Option<&Path> {
        let directory = self.directory.as_ref()?;
        let active = self.active.as_ref()?;
        if !Rc::ptr_eq(directory, active)
            || directory.session != session
            || directory.browser.profile() != profile
        {
            return None;
        }
        directory.paths.get(source_row).map(PathBuf::as_path)
    }

    pub fn select_source(
        &mut self,
        player: &mut Player,
        slot: usize,
        selected: SourceRow,
        session: u64,
    ) -> Option<PlaylistRequest> {
        let directory = self.directory.as_ref()?;
        if session != directory.session || directory.browser.row(slot.checked_sub(1)?)? != selected
        {
            return None;
        }
        let request = player.play_source(&directory.browser, &selected).ok()?;
        if self
            .active
            .as_ref()
            .is_none_or(|a| !Rc::ptr_eq(a, directory))
        {
            self.album = None;
        }
        self.active = Some(directory.clone());
        self.row = slot;
        Some(request)
    }

    pub fn granted_path(
        &self,
        player: &Player,
        request: &PlaylistRequest,
        session: u64,
    ) -> Option<PathBuf> {
        let active = self.active.as_ref()?;
        let index = player.source_target(&active.browser)?;
        if session != active.session
            || !player.awaiting_playlist(request)
            || active.browser.row(index)?.media() != request.media()
        {
            return None;
        }
        active.paths.get(index).cloned()
    }

    pub(super) fn detach_source(&mut self) {
        self.active = None;
        self.album = None;
    }

    pub(super) fn visible_target(&self, player: &Player) -> Option<usize> {
        if let Some(directory) = &self.directory {
            if Rc::ptr_eq(directory, self.active.as_ref()?) {
                return player.source_target(&directory.browser)?.checked_add(1);
            }
            return None;
        }
        if player.follows_batch(&self.batch) {
            player.queue_target()
        } else {
            None
        }
    }

    pub fn can_select(&self, player: &Player) -> bool {
        self.batch
            .items()
            .get(self.row)
            .is_some_and(|item| match item.intent() {
                OpenIntent::Media | OpenIntent::Image => true,
                OpenIntent::Play => {
                    player.phase() == Phase::Failed && self.visible_target(player) == Some(self.row)
                }
                _ => false,
            })
    }

    pub fn select(&mut self, player: &mut Player) -> Option<OpenRequest> {
        if self.directory.is_some() || !self.can_select(player) {
            return None;
        }
        let request = player.open_batch(&self.batch, self.row)?;
        self.active = None;
        if player.queue_row().is_none() {
            self.album = None;
        }
        if self.batch.start_row() != Some(self.row) {
            self.batch.select_media(self.row);
        }
        Some(request)
    }

    /// Apply an already-issued request once, before the asynchronous file check.
    /// A browsing-only batch has no selected row until select() opens from it.
    /// Neither a matching path nor a matching row number grants that binding.
    pub fn follow(&mut self, player: &Player, request: &OpenRequest) -> Option<bool> {
        if !player.is_current(request.id()) || player.phase() != Phase::Opening {
            return None;
        }
        let selected = self.batch.start_row();
        if let Some(target) = self.visible_target(player)
            && selected != Some(target)
        {
            self.batch.select_media(target);
            // A mixed gesture can include a directory the user is inspecting.
            // Follow playback only while the browser is on the selected row.
            if Some(self.row) == selected {
                self.row = target;
            }
        }
        let album = match file_intent(request.path()) {
            OpenIntent::Image => request.path().parent(),
            _ => None,
        };
        let same_album = album.is_some() && self.album.as_deref() == album;
        self.album = album.map(PathBuf::from);
        Some(same_album)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::{LocalInput, QueueAction, QueueStep, State};
    use std::path::Path;

    fn keys() -> Vec<Option<MediaKey>> {
        use iris_app::resume::{ContentId, ContentRevision};
        let key = |n| {
            Some(MediaKey {
                profile: ProfileId(11),
                content: ContentId(n),
                revision: ContentRevision(1),
            })
        };
        vec![None, key(1), key(2)]
    }

    fn imported() -> LocalBatch {
        let root = PathBuf::from(if cfg!(windows) { "C:/album" } else { "/album" });
        LocalBatch::route([
            LocalInput::Directory {
                path: root.clone(),
                truncated: false,
            },
            LocalInput::Listed(root.join("one.png")),
            LocalInput::Listed(root.join("two.jpg")),
        ])
    }

    #[test]
    fn a_directory_click_and_every_step_require_current_row_and_profile_grants() {
        let mut rows = Navigation::default();
        let mut player = Player::default();
        assert!(rows.accept_library(imported(), keys(), ProfileId(11), 20));
        let first = rows.source().unwrap().row(0).unwrap();
        rows.row = 1;
        assert!(rows.select(&mut player).is_none());
        assert!(rows.select_source(&mut player, 1, first, 21).is_none());
        assert!(rows.select_source(&mut player, 2, first, 20).is_none());
        assert_eq!(player.phase(), Phase::Empty);
        let original = rows.select_source(&mut player, 1, first, 20).unwrap();
        let old = rows.select_source(&mut player, 1, first, 20).unwrap();
        assert_eq!(original.media(), old.media());
        assert!(rows.granted_path(&player, &original, 20).is_none());
        assert_eq!(player.phase(), Phase::Empty);
        assert_eq!(
            rows.granted_path(&player, &old, 20)
                .unwrap()
                .file_name()
                .unwrap(),
            "one.png"
        );
        assert!(rows.granted_path(&player, &old, 21).is_none());
        let Some(QueueAction::Resolve(next)) = player.step_queue(QueueStep::Next) else {
            panic!("a directory step must revalidate the next local grant");
        };
        assert!(rows.granted_path(&player, &old, 20).is_none());
        assert_eq!(rows.visible_target(&player), Some(2));
        assert!(rows.accept_library(imported(), keys(), ProfileId(11), 20));
        assert!(rows.select_source(&mut player, 1, first, 20).is_none());
        assert_eq!(rows.visible_target(&player), None);
        assert_eq!(
            rows.granted_path(&player, &next, 20)
                .unwrap()
                .file_name()
                .unwrap(),
            "two.jpg"
        );
        assert!(rows.accept(photos(), &mut player).is_some());
        assert!(rows.source().is_none());
        assert!(rows.granted_path(&player, &next, 20).is_none());
    }

    #[test]
    fn another_source_cannot_borrow_the_visible_directory_row_or_its_grant() {
        let mut rows = Navigation::default();
        let mut player = Player::default();
        assert!(rows.accept_library(imported(), keys(), ProfileId(11), 20));
        let selected = rows.source().unwrap().row(0).unwrap();
        let old = rows.select_source(&mut player, 1, selected, 20).unwrap();
        assert_eq!(rows.visible_target(&player), Some(1));
        assert!(rows.granted_path(&player, &old, 20).is_some());
        let other = SourceBrowser::new(ProfileId(11), [selected.media()]).unwrap();
        let fresh = player.play_source(&other, &other.row(0).unwrap()).unwrap();
        assert_eq!(old.media(), fresh.media());
        assert!(rows.granted_path(&player, &old, 20).is_none());
        assert!(rows.granted_path(&player, &fresh, 20).is_none());
        assert_eq!(rows.visible_target(&player), None);
        assert!(player.awaiting_playlist(&fresh));
    }

    #[test]
    fn incomplete_or_cross_profile_imports_do_not_replace_the_visible_grant() {
        let mut rows = Navigation::default();
        assert!(rows.accept_library(imported(), keys(), ProfileId(11), 1));
        let source = rows.source().unwrap().scope();
        let mut missing = keys();
        missing[1] = None;
        assert!(!rows.accept_library(imported(), missing, ProfileId(11), 1));
        assert!(!rows.accept_library(imported(), Vec::new(), ProfileId(11), 1));
        assert!(!rows.accept_library(imported(), keys(), ProfileId(12), 2));
        assert!(!rows.accept_library(photos(), keys(), ProfileId(11), 1));
        let root = imported().items()[0].path().unwrap().to_owned();
        for (truncated, file) in [(true, "one.png"), (false, "nested/one.png")] {
            let invalid = LocalBatch::route([
                LocalInput::Directory {
                    path: root.clone(),
                    truncated,
                },
                LocalInput::Listed(root.join(file)),
                LocalInput::Listed(root.join("two.jpg")),
            ]);
            assert!(!rows.accept_library(invalid, keys(), ProfileId(11), 1));
        }
        assert_eq!(rows.source().unwrap().scope(), source);
    }

    #[test]
    fn an_empty_scan_clears_visible_rows_without_revoking_the_selected_queue() {
        let mut rows = Navigation::default();
        let mut player = Player::default();
        assert!(rows.accept_library(imported(), keys(), ProfileId(11), 20));
        let selected = rows.source().unwrap().row(1).unwrap();
        let request = rows.select_source(&mut player, 2, selected, 20).unwrap();
        let folder = rows.batch.items()[0].path().unwrap().join("empty");
        let empty = LocalBatch::route([LocalInput::Directory {
            path: folder,
            truncated: false,
        }]);
        assert!(rows.accept_library(empty, vec![None], ProfileId(11), 20));
        assert!(rows.source().unwrap().is_empty());
        assert_eq!(rows.row, 0);
        assert!(rows.select_source(&mut player, 2, selected, 20).is_none());
        assert!(!rows.can_select(&player));
        assert_eq!(rows.visible_target(&player), None);
        assert!(
            rows.granted_path(&player, &request, 20)
                .unwrap()
                .ends_with("two.jpg")
        );
    }

    fn photos() -> LocalBatch {
        LocalBatch::route([
            LocalInput::File("readme.txt".into()),
            LocalInput::File("a/1.png".into()),
            LocalInput::File("a/2.jpg".into()),
            LocalInput::File("b/3.png".into()),
        ])
    }

    fn next(player: &mut Player) -> OpenRequest {
        let Some(QueueAction::Open(request)) = player.step_queue(QueueStep::Next) else {
            panic!("no next row");
        };
        request
    }

    #[test]
    fn browsing_another_folder_does_not_rebind_the_old_queue() {
        let mut rows = Navigation::default();
        let mut player = Player::default();
        let first = rows.accept(photos(), &mut player).unwrap();
        assert_eq!(rows.row, 1);
        assert_eq!(rows.follow(&player, &first), Some(false));
        assert!(player.observe(first.id(), State::default()));
        let folder = LocalBatch::route([
            LocalInput::Directory {
                path: "a".into(),
                truncated: false,
            },
            LocalInput::Listed("a/1.png".into()),
            LocalInput::Listed("a/2.jpg".into()),
        ]);
        assert!(rows.accept(folder, &mut player).is_none());
        let next = next(&mut player);
        assert_eq!(rows.follow(&player, &next), Some(true));
        assert_eq!(rows.row, 0);
        assert_eq!(rows.batch.start_row(), None);
        rows.row = 2;
        let manual = rows.select(&mut player).unwrap();
        assert_eq!(manual.path(), next.path());
        assert_eq!(rows.follow(&player, &manual), Some(false));
        assert_eq!(rows.batch.start_row(), Some(2));
        assert_eq!(rows.follow(&player, &next), None);
        assert!(!player.failed(next.id()));
        assert!(player.failed(manual.id()));
        assert!(rows.can_select(&player));
        let retry = rows.select(&mut player).unwrap();
        assert_ne!(retry.id(), manual.id());
        assert_eq!(retry.path(), Path::new("a/2.jpg"));
    }

    #[test]
    fn follow_the_requested_row_once_and_reset_the_view_outside_its_album() {
        let mut rows = Navigation::default();
        let mut player = Player::default();
        let first = rows.accept(photos(), &mut player).unwrap();
        assert_eq!(rows.follow(&player, &first), Some(false));
        assert!(player.observe(first.id(), State::default()));
        let second = next(&mut player);
        assert_eq!(rows.follow(&player, &second), Some(true));
        assert_eq!(rows.row, 2);
        assert_eq!(rows.batch.start_row(), Some(2));
        assert_eq!(rows.batch.items()[1].intent(), OpenIntent::Image);
        assert!(!rows.can_select(&player));
        assert!(player.failed(second.id()));
        assert_eq!(rows.row, 2);
        assert_eq!(player.queue_row(), Some(1));
        let third = next(&mut player);
        assert_eq!(rows.follow(&player, &third), Some(false));
        assert_eq!(rows.row, 3);
        assert_eq!(rows.follow(&player, &second), None);
        assert_eq!(rows.row, 3);
    }

    #[test]
    fn autoplay_preserves_the_directory_row_the_user_is_browsing() {
        let mut player = Player::default();
        let mut rows = Navigation::default();
        let mixed = LocalBatch::route([
            LocalInput::File("first.mp4".into()),
            LocalInput::Directory {
                path: "set".into(),
                truncated: false,
            },
            LocalInput::Listed("set/still.png".into()),
            LocalInput::Listed("set/take.mp4".into()),
            LocalInput::File("second.mp4".into()),
        ]);
        let first = rows.accept(mixed, &mut player).unwrap();
        assert_eq!(rows.follow(&player, &first), Some(false));
        assert!(player.observe(first.id(), State::default()));
        // Browsing a listed candidate does not request it yet.
        rows.row = 2;
        assert!(rows.can_select(&player));
        assert!(player.observe(
            first.id(),
            State {
                ended: true,
                ..State::default()
            }
        ));
        let Some(QueueAction::Open(auto)) = player.advance_on_eof(first.id()) else {
            panic!("expected the next explicit file");
        };
        assert_eq!(auto.path(), Path::new("second.mp4"));
        assert_eq!(rows.follow(&player, &auto), Some(false));
        assert_eq!(rows.batch.start_row(), Some(4));
        assert_eq!(rows.row, 2);
        let picked = rows.select(&mut player).unwrap();
        assert_eq!(picked.path(), Path::new("set/still.png"));
        assert_eq!(rows.follow(&player, &picked), Some(false));
        assert!(!player.failed(auto.id()));
        assert!(player.advance_on_eof(first.id()).is_none());
        assert_eq!(next(&mut player).path(), Path::new("set/take.mp4"));
    }

    #[test]
    fn a_document_batch_remains_visible_across_eof_and_a_failed_queue_switch() {
        let mut player = Player::default();
        let mut rows = Navigation::default();
        let batch = LocalBatch::route(
            ["a.mp4", "bad.mp4", "c.mp4"].map(|path| LocalInput::File(path.into())),
        );
        let first = rows.accept(batch, &mut player).unwrap();
        assert_eq!(rows.follow(&player, &first), Some(false));
        let docs = LocalBatch::route(
            ["a.pdf", "b.pdf", "c.pdf"].map(|path| LocalInput::File(path.into())),
        );
        assert!(rows.accept(docs, &mut player).is_none());
        rows.row = 2;
        assert!(player.observe(
            first.id(),
            State {
                ended: true,
                ..State::default()
            }
        ));
        let Some(QueueAction::Open(bad)) = player.advance_on_eof(first.id()) else {
            panic!("expected auto-advance");
        };
        assert_eq!(rows.follow(&player, &bad), Some(false));
        assert_eq!(rows.row, 2);
        assert!(player.failed(bad.id()));
        assert!(!rows.can_select(&player));
        assert!(player.advance_on_eof(bad.id()).is_none());
        let third = next(&mut player);
        assert_eq!(third.path(), Path::new("c.mp4"));
        assert_eq!(rows.follow(&player, &third), Some(false));
        assert_eq!(rows.batch.start_row(), None);
        assert_eq!(
            rows.batch.items()[rows.row].path(),
            Some(Path::new("c.pdf"))
        );
    }
}
