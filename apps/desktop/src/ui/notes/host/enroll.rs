//! Enrolls an unlisted local file into the library when a note references it.
use super::Piece;
use crate::{
    library::{self, Request},
    ui::Desktop,
};
use gpui::Context;
use iris_app::{LoadId, resume::MediaKey};
use iris_base::fs_util::FileStamp;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

const PATIENCE: Duration = Duration::from_millis(600);
type Make = Box<dyn FnOnce(MediaKey) -> Piece>;

/// Local file identity observed when playback opened. Enrollment must verify
/// this exact stamp instead of binding a running load to an externally
/// replaced file at the same path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Opened {
    load: LoadId,
    path: PathBuf,
    stamp: FileStamp,
}

impl Opened {
    pub(super) fn new(load: LoadId, path: PathBuf, stamp: FileStamp) -> Self {
        Self { load, path, stamp }
    }

    pub(super) fn stamp_for(&self, load: LoadId, path: &Path) -> Option<FileStamp> {
        (self.load == load && self.path == path && path.is_absolute()).then_some(self.stamp)
    }
}

pub(super) enum File {
    Known(MediaKey),
    Unlisted(PathBuf, FileStamp),
}

pub(super) struct Enrolling {
    owner: (u64, u64),
    load: LoadId,
    waiting: Vec<Make>,
    _request: Request,
}

impl Desktop {
    pub(in crate::ui) fn remember_open_file(
        &mut self,
        load: LoadId,
        path: PathBuf,
        stamp: FileStamp,
    ) {
        self.notes.opened = Some(Opened::new(load, path, stamp));
    }

    pub(in crate::ui) fn clear_open_file(&mut self) {
        self.notes.opened = None;
        self.notes.enrolling.clear();
    }

    pub(super) fn unlisted_file(&self) -> Option<(&Path, FileStamp)> {
        if self.source_playback.is_some() || !self.notes_showing() {
            return None;
        }
        let load = self.command_owner()?;
        let path = self
            .inputs
            .current_path(&self.player)
            .filter(|p| p.is_absolute())?;
        let stamp = self.notes.opened.as_ref()?.stamp_for(load, path)?;
        Some((path, stamp))
    }

    pub(super) fn note_file(&self, load: LoadId) -> Option<File> {
        if self.command_owner() != Some(load) {
            return None;
        }
        self.current_media()
            .map(|t| File::Known(t.media))
            .or_else(|| {
                self.unlisted_file()
                    .map(|(path, stamp)| File::Unlisted(path.to_owned(), stamp))
            })
    }

    pub(super) fn attach_to_notes(
        &mut self,
        load: LoadId,
        piece: impl FnOnce(MediaKey) -> Piece + 'static,
        cx: &mut Context<Self>,
    ) {
        self.attach_file_to_notes(self.note_file(load), load, piece, cx);
    }

    pub(super) fn attach_file_to_notes(
        &mut self,
        file: Option<File>,
        load: LoadId,
        piece: impl FnOnce(MediaKey) -> Piece + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = self.note_owner() else {
            return;
        };
        if let Some(e) = self
            .notes
            .enrolling
            .iter_mut()
            .find(|e| e.load == load && e.owner == owner)
        {
            return e.waiting.push(Box::new(piece));
        }
        if let Some(target) = self.current_media().filter(|t| t.load == load) {
            return self.hand_to_notes(piece(target.media), cx);
        }
        let (path, stamp) = match file {
            Some(File::Known(key)) if key.profile.0 == owner.0 => {
                return self.hand_to_notes(piece(key), cx);
            }
            Some(File::Known(_)) => return,
            Some(File::Unlisted(path, stamp)) => (path, stamp),
            None => return self.tell_local_only(cx),
        };
        let Some(client) = self.profile.clone() else {
            return;
        };
        let _request = Request::default();
        let token = _request.token();
        self.notes.enrolling.push(Enrolling {
            owner,
            load,
            waiting: vec![Box::new(piece)],
            _request,
        });
        let work = cx
            .background_executor()
            .spawn(async move { library::add(&client, path, stamp, token).await });
        cx.spawn(async move |view, cx| {
            let found = work.await;
            let _ = view.update(cx, |v, cx| v.enrolled(load, found, cx));
        })
        .detach();
        cx.spawn(async move |view, cx| {
            cx.background_executor().timer(PATIENCE).await;
            let _ = view.update(cx, |v, cx| {
                let has_entry = v.notes.enrolling.iter().any(|e| e.load == load);
                if enrolling_notice_eligible(has_entry, v.player.is_current(load), v.player.phase())
                {
                    let msg = v.appearance.label(
                        "文件较大，正在读取，读完就插入",
                        "This is a large file. It is being read and will be inserted shortly",
                    );
                    v.notify_notes(msg, false, cx);
                }
            });
        })
        .detach();
    }

    fn enrolled(
        &mut self,
        load: LoadId,
        found: Result<MediaKey, library::ReadError>,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = self.notes.enrolling.iter().position(|e| e.load == load) else {
            return;
        };
        let entry = self.notes.enrolling.remove(at);
        if self.note_owner() != Some(entry.owner) || self.player.phase() == iris_app::Phase::Closed
        {
            return;
        }
        match found {
            Ok(key) => {
                let current = self.player.is_current(load);
                if current {
                    self.know_media(key, load);
                    self.follow_notes(cx);
                }
                if current && (self.notes.followed() || self.notes.docked()) {
                    entry
                        .waiting
                        .into_iter()
                        .for_each(|make| self.hand_to_notes(make(key), cx));
                }
                cx.notify();
            }
            Err(error) if enrolling_error_eligible(self.player.is_current(load)) => {
                self.notify_notes(error.message(self.appearance.english()), true, cx);
            }
            Err(_) => {}
        }
    }
}

fn enrolling_notice_eligible(has_entry: bool, is_current: bool, phase: iris_app::Phase) -> bool {
    has_entry && is_current && phase != iris_app::Phase::Closed
}

fn enrolling_error_eligible(is_current: bool) -> bool {
    is_current
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::Player;

    #[test]
    fn opened_stamp_matches_only_the_exact_load_and_absolute_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let file = root.join("clip.mp4");
        let other = root.join("other.mp4");
        std::fs::write(&file, b"take A").unwrap();
        std::fs::write(&other, b"take B").unwrap();
        let stamp = FileStamp::read(&file).unwrap().unwrap();

        let mut player = Player::default();
        let first = player.open(file.clone()).unwrap().id();
        let second = player.open(other.clone()).unwrap().id();

        let opened = Opened::new(first, file.clone(), stamp);
        assert_eq!(opened.stamp_for(first, &file), Some(stamp));
        assert_eq!(opened.stamp_for(second, &file), None);
        assert_eq!(opened.stamp_for(first, &other), None);
        assert_eq!(
            opened.stamp_for(first, Path::new("relative/clip.mp4")),
            None
        );
    }

    #[test]
    fn ir043_enrolling_cancel_and_current_load_guards_block_stale_notice_and_errors() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let first_file = root.join("first.mp4");
        let second_file = root.join("second.mp4");
        std::fs::write(&first_file, b"a").unwrap();
        std::fs::write(&second_file, b"b").unwrap();

        let mut player = Player::default();
        let first = player.open(first_file).unwrap().id();
        let request = Request::default();
        let token = request.token();
        let mut enrolling = vec![Enrolling {
            owner: (1, 1),
            load: first,
            waiting: Vec::new(),
            _request: request,
        }];

        // Live current load is eligible for both 600ms notice and error toast.
        assert!(enrolling_notice_eligible(
            enrolling.iter().any(|e| e.load == first),
            player.is_current(first),
            player.phase()
        ));
        assert!(enrolling_error_eligible(player.is_current(first)));

        // Switching media makes old load non-current -> blocks both notice and error toast.
        let _second = player.open(second_file).unwrap().id();
        assert!(!enrolling_notice_eligible(
            enrolling.iter().any(|e| e.load == first),
            player.is_current(first),
            player.phase()
        ));
        assert!(!enrolling_error_eligible(player.is_current(first)));

        // Clearing enrolling immediately cancels the underlying Request CancelToken.
        assert!(!token.is_cancelled());
        enrolling.clear();
        assert!(token.is_cancelled());

        // Closed phase blocks 600ms notice even if an entry somehow remained.
        player.close();
        assert!(!enrolling_notice_eligible(true, true, player.phase()));
    }
}
