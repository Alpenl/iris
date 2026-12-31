//! A link in a note names a file by its contents. A file the user simply
//! opened has not been read for that yet, so the first thing a note takes
//! from it adds this one file to the library. Playback goes on meanwhile.
use super::Piece;
use crate::{
    library::{self, Request},
    ui::Desktop,
};
use gpui::Context;
use iris_app::{LoadId, resume::MediaKey};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// Reading a short clip takes no time. Say something only when it does.
const PATIENCE: Duration = Duration::from_millis(600);

type Make = Box<dyn FnOnce(MediaKey) -> Piece>;

pub(super) enum File {
    Known(MediaKey),
    Unlisted(PathBuf),
}

/// What notes took from a file while it is being read, in order.
pub(super) struct Enrolling {
    load: LoadId,
    waiting: Vec<Make>,
    /// Closing the window stops the reader.
    _request: Request,
}

impl Desktop {
    /// The local file on show, when the library may still have to learn of it.
    pub(super) fn unlisted_file(&self) -> Option<&Path> {
        if self.source_playback.is_some() || !self.notes_showing() {
            return None;
        }
        self.inputs
            .current_path(&self.player)
            .filter(|path| path.is_absolute())
    }

    pub(super) fn note_file(&self, load: LoadId) -> Option<File> {
        if self.command_owner() != Some(load) {
            return None;
        }
        match self.current_media() {
            Some(target) => Some(File::Known(target.media)),
            None => self
                .unlisted_file()
                .map(|path| File::Unlisted(path.to_owned())),
        }
    }

    pub(super) fn attach_to_notes(
        &mut self,
        load: LoadId,
        piece: impl FnOnce(MediaKey) -> Piece + 'static,
        cx: &mut Context<Self>,
    ) {
        let file = self.note_file(load);
        self.attach_file_to_notes(file, load, piece, cx);
    }

    pub(super) fn attach_file_to_notes(
        &mut self,
        file: Option<File>,
        load: LoadId,
        piece: impl FnOnce(MediaKey) -> Piece + 'static,
        cx: &mut Context<Self>,
    ) {
        let pending = self
            .notes
            .enrolling
            .iter_mut()
            .find(|entry| entry.load == load);
        if let Some(entry) = pending {
            entry.waiting.push(Box::new(piece));
            return;
        }
        // The file may have been added while the picture was being made.
        let known = self.current_media().filter(|target| target.load == load);
        if let Some(target) = known {
            return self.hand_to_notes(piece(target.media), cx);
        }
        let path = match file {
            Some(File::Known(key)) => return self.hand_to_notes(piece(key), cx),
            Some(File::Unlisted(path)) => path,
            None => {
                return self.tell_notes(
                    "只有本机上的文件才能记进笔记",
                    "Only files on this computer can go into a note",
                    cx,
                );
            }
        };
        let Some(client) = self.profile.clone() else {
            return;
        };
        let request = Request::default();
        let token = request.token();
        self.notes.enrolling.push(Enrolling {
            load,
            waiting: vec![Box::new(piece)],
            _request: request,
        });
        let work = cx
            .background_executor()
            .spawn(async move { library::add(&client, path, token).await });
        cx.spawn(async move |view, cx| {
            let found = work.await;
            let _ = view.update(cx, |view, cx| view.enrolled(load, found, cx));
        })
        .detach();
        let patience = cx.background_executor().timer(PATIENCE);
        cx.spawn(async move |view, cx| {
            patience.await;
            let _ = view.update(cx, |view, cx| {
                if view.notes.enrolling.iter().any(|entry| entry.load == load) {
                    view.inform_notes(
                        view.appearance.label(
                            "文件较大，正在读取，读完就插入",
                            "This is a large file. It is being read and will be inserted shortly",
                        ),
                        cx,
                    );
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
        let entries = &mut self.notes.enrolling;
        let Some(at) = entries.iter().position(|entry| entry.load == load) else {
            return;
        };
        let entry = entries.remove(at);
        match found {
            Ok(key) => {
                // Another file may be on show by now. The note still gets
                // what was taken from this one.
                if self.player.is_current(load) {
                    self.know_media(key, load);
                    self.follow_notes(cx);
                }
                for make in entry.waiting {
                    self.hand_to_notes(make(key), cx);
                }
                cx.notify();
            }
            Err(error) => self.report_to_notes(error.message(self.appearance.english()), cx),
        }
    }
}
