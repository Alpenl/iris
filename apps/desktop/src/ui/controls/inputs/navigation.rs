//! Browsing can replace the visible rows without replacing playback.
use iris_app::{LocalBatch, OpenIntent, OpenRequest, Phase, Player, file_intent};
use std::path::PathBuf;

#[derive(Default)]
pub(super) struct Navigation {
    pub batch: LocalBatch,
    pub row: usize,
    album: Option<PathBuf>,
}

impl Navigation {
    pub fn accept(&mut self, batch: LocalBatch, player: &mut Player) -> Option<OpenRequest> {
        self.row = batch.start_row().unwrap_or_default();
        self.batch = batch;
        let request = player.open_batch(&self.batch, self.batch.start_row()?)?;
        self.album = None;
        Some(request)
    }

    pub fn can_select(&self, player: &Player) -> bool {
        self.batch
            .items()
            .get(self.row)
            .is_some_and(|item| match item.intent() {
                OpenIntent::Media | OpenIntent::Image => true,
                OpenIntent::Play => {
                    player.phase() == Phase::Failed && player.queue_target() == Some(self.row)
                }
                _ => false,
            })
    }

    pub fn select(&mut self, player: &mut Player) -> Option<OpenRequest> {
        if !self.can_select(player) {
            return None;
        }
        let request = player.open_batch(&self.batch, self.row)?;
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
        if let Some(selected) = self.batch.start_row()
            && let Some(target) = player.queue_target()
            && selected != target
        {
            self.batch.select_media(target);
            // A mixed gesture can include a directory the user is inspecting.
            // Follow playback only while the browser is on the selected row.
            if self.row == selected {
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
