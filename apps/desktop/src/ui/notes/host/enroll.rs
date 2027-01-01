//! Enrolls an unlisted local file into the library when a note references it.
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

const PATIENCE: Duration = Duration::from_millis(600);
type Make = Box<dyn FnOnce(MediaKey) -> Piece>;

pub(super) enum File {
    Known(MediaKey),
    Unlisted(PathBuf),
}

pub(super) struct Enrolling {
    load: LoadId,
    waiting: Vec<Make>,
    _request: Request,
}

impl Desktop {
    pub(super) fn unlisted_file(&self) -> Option<&Path> {
        (self.source_playback.is_none() && self.notes_showing())
            .then(|| {
                self.inputs
                    .current_path(&self.player)
                    .filter(|p| p.is_absolute())
            })
            .flatten()
    }

    pub(super) fn note_file(&self, load: LoadId) -> Option<File> {
        (self.command_owner() == Some(load))
            .then(|| {
                self.current_media()
                    .map(|t| File::Known(t.media))
                    .or_else(|| self.unlisted_file().map(|p| File::Unlisted(p.to_owned())))
            })
            .flatten()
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
        if let Some(entry) = self.notes.enrolling.iter_mut().find(|e| e.load == load) {
            return entry.waiting.push(Box::new(piece));
        }
        if let Some(target) = self.current_media().filter(|t| t.load == load) {
            return self.hand_to_notes(piece(target.media), cx);
        }
        let path = match file {
            Some(File::Known(key)) => return self.hand_to_notes(piece(key), cx),
            Some(File::Unlisted(path)) => path,
            None => return self.tell_local_only(cx),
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
            let _ = view.update(cx, |v, cx| v.enrolled(load, found, cx));
        })
        .detach();
        cx.spawn(async move |view, cx| {
            cx.background_executor().timer(PATIENCE).await;
            let _ = view.update(cx, |v, cx| {
                if v.notes.enrolling.iter().any(|e| e.load == load) {
                    v.notify_notes(
                        v.appearance.label(
                            "文件较大，正在读取，读完就插入",
                            "This is a large file. It is being read and will be inserted shortly",
                        ),
                        false,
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
        let Some(at) = self.notes.enrolling.iter().position(|e| e.load == load) else {
            return;
        };
        let entry = self.notes.enrolling.remove(at);
        match found {
            Ok(key) => {
                if self.player.is_current(load) {
                    self.know_media(key, load);
                    self.follow_notes(cx);
                }
                entry
                    .waiting
                    .into_iter()
                    .for_each(|make| self.hand_to_notes(make(key), cx));
                cx.notify();
            }
            Err(error) => self.notify_notes(error.message(self.appearance.english()), true, cx),
        }
    }
}
