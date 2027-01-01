//! The player's side of notes: panel seating, jumping, and capturing media pieces.
use super::{Insert, Kind, Media, NotesView, Place, Spot};
use crate::{
    startup::{Mode, Selection},
    ui::{
        Desktop,
        kit::Appearance,
        sides::{Seats, Side, TOOLS, Width},
    },
};
use gpui::{Context, Entity, Subscription, Task, Window};
use iris_app::{Action, LoadId, Phase, Receipt, resume::MediaKey};
use std::time::Duration;

mod enroll;
mod frame;
mod jump;
mod panel;
use jump::Landing;

pub(in crate::ui) enum Piece {
    Page(MediaKey),
    Time(MediaKey, Duration),
    Frame(MediaKey, Duration, Vec<u8>),
    Caption(MediaKey, Duration, String),
    Point(MediaKey, f32, f32),
    Excerpt(String),
}

struct Link {
    view: Entity<NotesView>,
    media: Option<Media>,
    second: Option<u64>,
    marks_rev: Option<u64>,
    moments: Vec<Duration>,
    points: Vec<(f32, f32)>,
    _changes: Subscription,
}

/// Held by each player window.
pub(in crate::ui) struct Capture {
    panel: Option<panel::Panel>,
    width: Width,
    typing: bool,
    link: Option<Link>,
    look: Option<Appearance>,
    jump: jump::Jump,
    flash: Option<((f32, f32), Task<()>)>,
    enrolling: Vec<enroll::Enrolling>,
}

impl Default for Capture {
    fn default() -> Self {
        Self {
            panel: None,
            width: Width::tools(),
            typing: false,
            link: None,
            look: None,
            jump: Default::default(),
            flash: None,
            enrolling: Vec::new(),
        }
    }
}

impl Capture {
    pub(in crate::ui) fn side(&self) -> Option<Side> {
        self.panel.as_ref().map(|_| self.width.side(false))
    }
    pub(in crate::ui) fn docked(&self) -> bool {
        self.panel.is_some()
    }
    pub(in crate::ui) fn followed(&self) -> bool {
        self.link.is_some()
    }
    pub(in crate::ui) fn typing(&self) -> bool {
        self.typing
    }
    pub(in crate::ui) fn moments(&self) -> &[Duration] {
        self.link.as_ref().map_or(&[], |l| &l.moments)
    }
    pub(in crate::ui) fn points(&self) -> &[(f32, f32)] {
        self.link.as_ref().map_or(&[], |l| &l.points)
    }
    pub(in crate::ui) fn flash(&self) -> Option<(f32, f32)> {
        self.flash.as_ref().map(|(p, _)| *p)
    }
}

const BLOCKED: (&str, &str) = (
    "先关掉播放窗口里的面板",
    "Close the panel in the player first",
);
const MISSING: (&str, &str) = ("找不到这个文件", "This file is missing");

fn to_media((key, title, kind): (Option<MediaKey>, &str, Kind)) -> Media {
    Media {
        key,
        title: title.to_owned(),
        kind,
    }
}

impl Desktop {
    pub(in crate::ui) fn open_notes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.takes_notes(cx) {
            self.show_notes(None, window, cx);
        }
    }

    pub(in crate::ui) fn open_note_excerpt(
        &mut self,
        owner: (u64, u64),
        excerpt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.note_owner() == Some(owner) && self.takes_notes(cx) {
            self.show_notes(Some(excerpt), window, cx);
        }
    }

    pub(in crate::ui) fn keep_note_text(
        &mut self,
        owner: (u64, u64),
        text: String,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(kept) = Self::store_note_text(owner, text, cx) else {
            return;
        };
        let msg = if kept {
            (
                "未提交的文字已留在笔记里",
                "Your unsent text is kept in notes",
            )
        } else {
            (
                "未提交的文字属于另一份资料，没有保存",
                "Your unsent text belongs to another profile and was not saved",
            )
        };
        let msg = self.appearance.label(msg.0, msg.1);
        let view = cx.weak_entity();
        cx.defer(move |cx| {
            _ = view.update(cx, |v, cx| {
                v.message = Some(msg);
                cx.notify();
            });
        });
    }

    pub(in crate::ui) fn notes_available(&self) -> bool {
        self.notes_eligible() && self.player.phase() != Phase::Closed
    }

    pub(in crate::ui) fn notes_eligible(&self) -> bool {
        self.mode == Mode::Normal && self.profile.is_some() && self.reference.is_none()
    }

    pub(super) fn note_owner(&self) -> Option<(u64, u64)> {
        self.notes_eligible()
            .then_some(self.profile.as_ref()?)
            .map(|p| (p.profile_id(), p.session_id()))
    }

    fn takes_notes(&mut self, cx: &mut Context<Self>) -> bool {
        if self.player.phase() == Phase::Closed {
            return false;
        }
        if !self.notes_eligible() {
            self.message = Some(self.appearance.label(
                "这个窗口不保存资料，不能记笔记",
                "This window keeps no records, so notes are off",
            ));
            cx.notify();
            return false;
        }
        true
    }

    /// A reason to sit beside this player: something is showing, and no
    /// document covers the place where the panel would stand.
    pub(in crate::ui) fn notes_fit(&self) -> bool {
        self.takes_media() && self.document.is_none()
    }

    fn takes_media(&self) -> bool {
        use Phase::*;
        matches!(self.player.phase(), Opening | Playing | Paused | Ended)
    }

    pub(in crate::ui) fn notes_showing(&self) -> bool {
        self.notes_eligible() && self.takes_media()
    }

    pub(in crate::ui) fn notes_covered(&self) -> bool {
        self.document.is_some()
    }

    fn resync_notes_seat(&mut self, was: Seats, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_sides(window, cx);
        self.fit_sides(TOOLS, was, window, cx);
        cx.notify();
    }

    pub(in crate::ui) fn seat_notes(
        &mut self,
        view: Entity<NotesView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was = self.gallery.seats(window);
        (self.notes.panel, self.notes.look) = (Some(panel::Panel::new(view, cx)), None);
        self.gallery.bring_forward(TOOLS);
        self.resync_notes_seat(was, window, cx);
    }

    pub(in crate::ui) fn unseat_notes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.notes_focused(window, cx);
        self.gallery.release();
        let was = self.gallery.seats(window);
        self.notes.panel = None;
        self.notes.width.cancel();
        if focused {
            window.focus(&self.focus, cx);
        }
        self.resync_notes_seat(was, window, cx);
    }

    pub(in crate::ui) fn link_notes(&mut self, view: Entity<NotesView>, cx: &mut Context<Self>) {
        let changes = cx.observe(&view, |v, _, cx| v.refresh_note_marks(cx));
        let media = self.media_parts().map(to_media);
        view.update(cx, |v, cx| v.set_media(media.clone(), cx));
        self.notes.link = Some(Link {
            view,
            media,
            second: None,
            marks_rev: None,
            moments: Vec::new(),
            points: Vec::new(),
            _changes: changes,
        });
        self.refresh_note_marks(cx);
        self.follow_notes(cx);
    }

    pub(in crate::ui) fn unlink_notes(&mut self, cx: &mut Context<Self>) {
        self.photo.cancel_pick();
        self.notes.link = None;
        cx.notify();
    }

    fn media_parts(&self) -> Option<(Option<MediaKey>, &str, Kind)> {
        let key = self.current_media().map(|t| t.media);
        if key.is_none() {
            self.unlisted_file()?;
        }
        let state = self.player.state();
        let kind = if state.still_image {
            Kind::Photo
        } else if state.can_step_frames || self.video.layout().is_some() {
            Kind::Video
        } else {
            Kind::Audio
        };
        Some((key, self.title.as_str(), kind))
    }

    pub(in crate::ui) fn follow_notes(&mut self, cx: &mut Context<Self>) {
        if self.notes.link.is_none() || self.player.phase() == Phase::Opening {
            return;
        }
        let (parts, state) = (self.media_parts(), self.player.state());
        let at = (parts.is_some() && !state.still_image).then_some(state.position);
        let changed =
            self.notes.link.as_ref().is_some_and(|l| {
                l.media.as_ref().map(|m| (m.key, m.title.as_str(), m.kind)) != parts
            });
        let media = changed.then(|| parts.map(to_media));
        let Some(link) = &mut self.notes.link else {
            return;
        };
        if let Some(media) = media {
            (link.media, link.marks_rev) = (media.clone(), None);
            link.view.update(cx, |v, cx| v.set_media(media, cx));
        }
        let second = at.map(|d| d.as_secs());
        if changed || link.second != second {
            link.second = second;
            link.view.update(cx, |v, cx| v.set_position(at, cx));
        }
        if changed {
            self.refresh_note_marks(cx);
        }
    }

    fn refresh_note_marks(&mut self, cx: &mut Context<Self>) {
        let Some(link) = &mut self.notes.link else {
            return;
        };
        let v = link.view.read(cx);
        if link.marks_rev == Some(v.marks_rev) {
            return;
        }
        link.marks_rev = Some(v.marks_rev);
        let (moments, points) = match link.media.as_ref().and_then(|m| Some((m.key?, m.kind))) {
            Some((k, Kind::Photo)) => (Vec::new(), v.points(k)),
            Some((k, _)) => (v.moments(k), Vec::new()),
            None => Default::default(),
        };
        if link.moments != moments || link.points != points {
            (link.moments, link.points) = (moments, points);
            cx.notify();
        }
    }

    pub(in crate::ui) fn dress_notes(&mut self, a: Appearance, cx: &mut Context<Self>) {
        if let Some(panel) = &self.notes.panel
            && self.notes.look != Some(a)
        {
            self.notes.look = Some(a);
            let view = panel.view.clone();
            cx.defer(move |cx| view.update(cx, |v, cx| v.set_appearance(a, cx)));
        }
    }

    fn tell_notes(&self, zh: &'static str, en: &'static str, cx: &mut Context<Self>) {
        self.notify_notes(self.appearance.label(zh, en), true, cx);
    }

    pub(super) fn tell_local_only(&self, cx: &mut Context<Self>) {
        self.tell_notes(
            "只有本机上的文件才能记进笔记",
            "Only files on this computer can go into a note",
            cx,
        );
    }

    pub(in crate::ui) fn capture_note(
        &mut self,
        kind: Insert,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.takes_media() || self.player.phase() == Phase::Opening {
            return self.tell_notes(
                "先打开一个视频、音频或图片",
                "Open a video, a song or a photo first",
                cx,
            );
        }
        let Some(load) = self.command_owner() else {
            return;
        };
        let state = self.player.state();
        let at = state.position;
        if state.still_image {
            if matches!(kind, Insert::Frame | Insert::Point) {
                self.pick_note_point(window, cx);
            } else {
                self.tell_notes("图片里没有这项内容", "A photo has none of that", cx);
            }
            return;
        }
        match kind {
            Insert::Time => self.attach_to_notes(load, move |m| Piece::Time(m, at), cx),
            Insert::Caption => match self.subtitles.shown_text().map(str::to_owned) {
                Some(text) => self.attach_to_notes(load, move |m| Piece::Caption(m, at, text), cx),
                None => self.tell_notes("现在没有字幕", "No subtitle is showing", cx),
            },
            Insert::Frame => self.capture_note_frame(load, at, window, cx),
            Insert::Point => self.tell_notes("只有图片能标位置", "Only photos can be marked", cx),
        }
    }

    fn capture_note_frame(
        &mut self,
        load: LoadId,
        at: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.player.state().can_step_frames && self.video.layout().is_none() {
            return self.tell_notes("现在没有画面", "There is no picture", cx);
        }
        let Some(owner) = self.note_owner() else {
            return;
        };
        let Some(file) = self.note_file(load) else {
            return self.tell_local_only(cx);
        };
        let Some(shot) = self.video.screenshot(load) else {
            return self.tell_notes(
                "暂时取不到这一帧，请再试一次",
                "Could not read this frame. Try again",
                cx,
            );
        };
        let work = cx
            .background_executor()
            .spawn(async move { frame::jpeg(shot) });
        cx.spawn_in(window, async move |view, cx| {
            let jpeg = work.await;
            let _ = view.update_in(cx, |v, _, cx| {
                if v.note_owner() != Some(owner)
                    || v.command_owner() != Some(load)
                    || (!v.notes.followed() && !v.notes.docked())
                {
                    return;
                }
                match jpeg {
                    Some(jpg) => {
                        let piece = move |m| Piece::Frame(m, at, jpg);
                        v.attach_file_to_notes(Some(file), load, piece, cx);
                    }
                    None => v.tell_notes(
                        "这一帧没能存成图片",
                        "This frame could not be saved as a picture",
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub(in crate::ui) fn note_point(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        if let Some(load) = self.command_owner() {
            self.attach_to_notes(load, move |m| Piece::Point(m, x, y), cx);
        }
    }

    pub(in crate::ui) fn begin_note(&mut self, cx: &mut Context<Self>) {
        if let Some(load) = self.command_owner() {
            self.attach_to_notes(load, Piece::Page, cx);
        }
    }

    pub(in crate::ui) fn jump_from_notes(
        &mut self,
        place: Place,
        spot: Spot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.notes.jump.cancel();
        let state = self.player.state();
        if self.current_media().is_some_and(|t| t.media == place.key)
            && self.takes_media()
            && self.player.phase() != Phase::Opening
        {
            let there = jump::landing(spot, state.duration, state.still_image);
            return self.land(there, false, cx);
        }
        let Some((owner, (path, client))) = self
            .note_owner()
            .filter(|&(pid, _)| place.key.profile.0 == pid)
            .zip(place.path.clone().zip(self.profile.clone()))
        else {
            return self.tell_notes(MISSING.0, MISSING.1, cx);
        };
        if self.modal_open() || self.choosing {
            return self.tell_notes(BLOCKED.0, BLOCKED.1, cx);
        }
        let (key, paused) = (
            place.key,
            self.player.phase() == Phase::Paused && !state.still_image,
        );
        let rev = self.inputs.slide_revision();
        let (ticket, token) = self
            .notes
            .jump
            .start(place, spot, paused, rev, self.command_owner());
        let check = path.clone();
        let work = cx.background_executor().spawn(async move {
            check
                .is_file()
                .then_some(crate::library::resolve(&client, check, token).await == Ok(Some(key)))
        });
        cx.spawn_in(window, async move |view, cx| {
            let found = work.await;
            _ = view.update_in(cx, |v, window, cx| {
                if v.note_owner() != Some(owner) {
                    return v.notes.jump.cancel();
                }
                if !v
                    .notes
                    .jump
                    .checked(ticket, v.inputs.slide_revision(), v.command_owner())
                {
                    return;
                }
                if v.modal_open() || v.choosing {
                    v.notes.jump.cancel();
                    return v.tell_notes(BLOCKED.0, BLOCKED.1, cx);
                }
                if found == Some(true) {
                    v.prepare_inputs(Selection::Paths(vec![path]), window, cx);
                    return v.notes.jump.opening(v.inputs.slide_revision());
                }
                v.notes.jump.cancel();
                match found {
                    Some(false) => v.land(Landing::Changed, false, cx),
                    _ => v.tell_notes(MISSING.0, MISSING.1, cx),
                }
            });
        })
        .detach();
    }

    pub(in crate::ui) fn note_load(&mut self, load: LoadId) {
        self.notes.jump.loading(self.inputs.slide_revision(), load);
    }

    pub(in crate::ui) fn note_load_failed(&mut self, load: LoadId, cx: &mut Context<Self>) {
        self.notes.jump.failed(load);
        self.follow_notes(cx);
    }

    pub(in crate::ui) fn arrive_from_notes(&mut self, load: LoadId, cx: &mut Context<Self>) {
        if !self.notes.jump.awaits(load)
            || self.player.phase() == Phase::Opening
            || self.command_owner() != Some(load)
        {
            return;
        }
        let (state, key) = (self.player.state(), self.current_media().map(|t| t.media));
        if self.history.is_some() && key.is_none() {
            self.notes.jump.cancel();
            return self.land(Landing::Changed, false, cx);
        }
        let Some(there) = self
            .notes
            .jump
            .arrive(load, key, state.duration, state.still_image)
        else {
            return;
        };
        if key.is_none() && there.landing != Landing::Changed {
            self.know_media(there.place.key, load);
        }
        self.land(there.landing, there.paused, cx);
    }

    fn land(&mut self, landing: Landing, pause: bool, cx: &mut Context<Self>) {
        match landing {
            Landing::Seek(at) => {
                self.perform(Action::Seek(at), cx);
                if pause && self.player.phase() == Phase::Playing {
                    self.perform(Action::Toggle, cx);
                }
            }
            Landing::Mark(x, y) => {
                self.notes.flash = Some((
                    (x, y),
                    cx.spawn(async move |view, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(1200))
                            .await;
                        _ = view.update(cx, |v, cx| {
                            v.notes.flash = None;
                            cx.notify();
                        });
                    }),
                ));
                self.photo.show([x, y]);
                cx.notify();
            }
            Landing::Stay => {}
            Landing::Beyond => self.tell_notes(
                "这个时间超过了文件的长度",
                "That time is past the end of the file",
                cx,
            ),
            Landing::Changed => self.tell_notes(
                "这个文件和笔记里记下的不一样了",
                "This is no longer the file the note was written for",
                cx,
            ),
        }
    }

    pub(in crate::ui) fn track_note_photo(&mut self, receipts: &[Receipt]) {
        for receipt in receipts {
            if let Receipt::Applied(cmd) = receipt
                && let Action::Video(action) = cmd.action()
            {
                self.photo.turned(action);
            }
        }
    }
}
