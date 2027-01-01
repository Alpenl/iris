//! The player's side of notes: where they are shown, jumping to what they
//! point at, and handing them the current time, frame, caption or point.
//! Which window holds the notes is decided for the whole process elsewhere.
use super::{Insert, Kind, Media, NotesView, Place, Spot};
use crate::{
    startup::{Mode, Selection},
    ui::{
        Desktop,
        kit::Appearance,
        sides::{Side, TOOLS, Width},
    },
};
use gpui::{Context, Entity, Subscription, Task, Window};
use iris_app::{Action, LoadId, Phase, Receipt, resume::MediaKey};
use iris_base::rt::CancelToken;
use std::time::Duration;

mod enroll;
mod frame;
mod jump;
mod panel;
use jump::Landing;

/// Something from the player for the open note.
pub(in crate::ui) enum Piece {
    Page(MediaKey),
    Time(MediaKey, Duration),
    Frame(MediaKey, Duration, Vec<u8>),
    Caption(MediaKey, Duration, String),
    Point(MediaKey, f32, f32),
    Excerpt(String),
}

impl Piece {
    pub(in crate::ui) fn put(
        self,
        view: &mut NotesView,
        window: &mut Window,
        cx: &mut Context<NotesView>,
    ) {
        match self {
            Self::Page(media) => view.begin(media, cx),
            Self::Time(media, at) => view.insert_time(media, at, window, cx),
            Self::Frame(media, at, jpeg) => view.insert_frame(media, at, jpeg, window, cx),
            Self::Caption(media, at, text) => view.insert_caption(media, at, text, window, cx),
            Self::Point(media, x, y) => view.insert_point(media, x, y, window, cx),
            Self::Excerpt(text) => view.annotate(text, window, cx),
        }
    }
}

/// Notes follow this window, whether they are beside it or on their own.
struct Link {
    view: Entity<NotesView>,
    media: Option<Media>,
    second: Option<u64>,
    moments: Vec<Duration>,
    points: Vec<(f32, f32)>,
    _changes: Subscription,
}

/// Held by each player window.
pub(in crate::ui) struct Capture {
    /// Present while notes sit beside this player.
    panel: Option<panel::Panel>,
    width: Width,
    /// Whether the keyboard was in the panel at the last frame.
    typing: bool,
    link: Option<Link>,
    /// Last look given to docked notes.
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
        self.link.as_ref().map_or(&[], |link| &link.moments)
    }

    pub(in crate::ui) fn points(&self) -> &[(f32, f32)] {
        self.link.as_ref().map_or(&[], |link| &link.points)
    }

    pub(in crate::ui) fn flash(&self) -> Option<(f32, f32)> {
        self.flash.as_ref().map(|(point, _)| *point)
    }
}

impl Desktop {
    pub(in crate::ui) fn open_notes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.takes_notes(cx) {
            self.show_notes(None, window, cx);
        }
    }

    /// The viewer has handed over a selected passage. Nothing is stored until saved.
    pub(in crate::ui) fn open_note_excerpt(
        &mut self,
        owner: (u64, u64),
        excerpt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.takes_notes(cx)
            && self
                .profile
                .as_ref()
                .is_some_and(|p| (p.profile_id(), p.session_id()) == owner)
        {
            self.show_notes(Some(excerpt), window, cx);
        }
    }

    /// A plugin lost its rights while the user still had a draft in it. The
    /// text is kept as written, without opening notes or moving the focus.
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
        let message = if kept {
            self.appearance.label(
                "未提交的文字已留在笔记里",
                "Your unsent text is kept in notes",
            )
        } else {
            self.appearance.label(
                "未提交的文字属于另一份资料，没有保存",
                "Your unsent text belongs to another profile and was not saved",
            )
        };
        // Whatever revoked the plugin may clear the message right after this.
        let view = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = view.update(cx, |view, cx| {
                view.message = Some(message);
                cx.notify();
            });
        });
    }

    fn takes_notes(&mut self, cx: &mut Context<Self>) -> bool {
        if self.player.phase() == Phase::Closed {
            return false;
        }
        let ready = self.keeps_notes();
        if !ready {
            self.message = Some(self.appearance.label(
                "这个窗口不保存资料，不能记笔记",
                "This window keeps no records, so notes are off",
            ));
            cx.notify();
        }
        ready
    }

    /// A reason to sit beside this player: something is showing, and no
    /// document covers the place where the panel would stand.
    pub(in crate::ui) fn notes_fit(&self) -> bool {
        self.takes_media() && self.document.is_none()
    }

    pub(in crate::ui) fn keeps_notes(&self) -> bool {
        self.mode == Mode::Normal && self.profile.is_some() && self.reference.is_none()
    }

    fn takes_media(&self) -> bool {
        matches!(
            self.player.phase(),
            Phase::Opening | Phase::Playing | Phase::Paused | Phase::Ended
        )
    }

    pub(in crate::ui) fn notes_showing(&self) -> bool {
        self.keeps_notes() && self.takes_media()
    }

    pub(in crate::ui) fn notes_covered(&self) -> bool {
        self.document.is_some()
    }

    pub(in crate::ui) fn seat_notes(
        &mut self,
        view: Entity<NotesView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was = self.gallery.seats(window);
        self.notes.panel = Some(panel::Panel::new(view, cx));
        self.notes.look = None;
        self.gallery.bring_forward(TOOLS);
        self.sync_sides(window, cx);
        self.fit_sides(TOOLS, was, window, cx);
        cx.notify();
    }

    pub(in crate::ui) fn unseat_notes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.notes_focused(window, cx);
        self.gallery.release();
        let was = self.gallery.seats(window);
        self.notes.panel = None;
        self.sync_sides(window, cx);
        self.fit_sides(TOOLS, was, window, cx);
        if focused {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    /// From here on notes hear about this window's file and clock.
    pub(in crate::ui) fn link_notes(&mut self, view: Entity<NotesView>, cx: &mut Context<Self>) {
        let changes = cx.observe(&view, |view, _, cx| view.refresh_note_marks(cx));
        let media = self.media_for_notes();
        view.update(cx, |view, cx| view.set_media(media.clone(), cx));
        self.notes.link = Some(Link {
            view,
            media,
            second: None,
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

    fn media_for_notes(&self) -> Option<Media> {
        let key = self.current_media().map(|target| target.media);
        if key.is_none() {
            self.unlisted_file()?;
        }
        let state = self.player.state();
        Some(Media {
            key,
            title: self.title.clone(),
            kind: if state.still_image {
                Kind::Photo
            } else if state.can_step_frames || self.video.layout().is_some() {
                Kind::Video
            } else {
                Kind::Audio
            },
        })
    }

    /// Pass on a changed file at once and the clock once a second.
    pub(in crate::ui) fn follow_notes(&mut self, cx: &mut Context<Self>) {
        // The previous file stays in charge until the next one is known.
        if self.notes.link.is_none() || self.player.phase() == Phase::Opening {
            return;
        }
        let media = self.media_for_notes();
        let state = self.player.state();
        let at = (media.is_some() && !state.still_image).then_some(state.position);
        let Some(link) = &mut self.notes.link else {
            return;
        };
        let changed = link.media != media;
        if changed {
            link.media = media.clone();
            link.view.update(cx, |view, cx| view.set_media(media, cx));
        }
        let second = at.map(|at| at.as_secs());
        if changed || link.second != second {
            link.second = second;
            link.view.update(cx, |view, cx| view.set_position(at, cx));
        }
        if changed {
            self.refresh_note_marks(cx);
        }
    }

    fn refresh_note_marks(&mut self, cx: &mut Context<Self>) {
        let Some(link) = &mut self.notes.link else {
            return;
        };
        let (moments, points) = match &link.media {
            Some(Media {
                key: Some(key),
                kind,
                ..
            }) => {
                let view = link.view.read(cx);
                match kind {
                    Kind::Photo => (Vec::new(), view.points(*key)),
                    Kind::Video | Kind::Audio => (view.moments(*key), Vec::new()),
                }
            }
            _ => Default::default(),
        };
        if link.moments != moments || link.points != points {
            link.moments = moments;
            link.points = points;
            cx.notify();
        }
    }

    /// Docked notes wear this window's colors, including those of a plugin.
    pub(in crate::ui) fn dress_notes(&mut self, a: Appearance, cx: &mut Context<Self>) {
        let Some(panel) = &self.notes.panel else {
            return;
        };
        if self.notes.look != Some(a) {
            self.notes.look = Some(a);
            let view = panel.view.clone();
            cx.defer(move |cx| view.update(cx, |view, cx| view.set_appearance(a, cx)));
        }
    }

    fn tell_notes(&self, zh: &'static str, en: &'static str, cx: &mut Context<Self>) {
        self.report_to_notes(self.appearance.label(zh, en), cx);
    }

    /// Gather what the note asked for from what is showing right now.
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
            // A photo has no clock, so its shortcut and button mean a point.
            if matches!(kind, Insert::Frame | Insert::Point) {
                self.pick_note_point(window, cx);
            } else {
                self.tell_notes("图片里没有这项内容", "A photo has none of that", cx);
            }
            return;
        }
        match kind {
            Insert::Time => self.attach_to_notes(load, move |media| Piece::Time(media, at), cx),
            Insert::Caption => {
                let text = self.subtitles.shown_text().map(str::to_owned);
                match text {
                    Some(text) => {
                        let piece = move |media| Piece::Caption(media, at, text);
                        self.attach_to_notes(load, piece, cx);
                    }
                    None => self.tell_notes("现在没有字幕", "No subtitle is showing", cx),
                }
            }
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
        let Some(shot) = self.video.screenshot(load) else {
            return self.tell_notes(
                "暂时取不到这一帧，请再试一次",
                "Could not read this frame. Try again",
                cx,
            );
        };
        // Asked now, since another file may be open once the picture is ready.
        let file = self.note_file(load);
        let work = cx
            .background_executor()
            .spawn(async move { frame::jpeg(shot) });
        cx.spawn_in(window, async move |view, cx| {
            let jpeg = work.await;
            let _ = view.update_in(cx, |view, _, cx| match jpeg {
                Some(jpeg) => {
                    let piece = move |media| Piece::Frame(media, at, jpeg);
                    view.attach_file_to_notes(file, load, piece, cx);
                }
                None => view.tell_notes(
                    "这一帧没能存成图片",
                    "This frame could not be saved as a picture",
                    cx,
                ),
            });
        })
        .detach();
    }

    /// The user clicked the photo at these fractions of the file.
    pub(in crate::ui) fn note_point(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        if let Some(load) = self.command_owner() {
            self.attach_to_notes(load, move |media| Piece::Point(media, x, y), cx);
        }
    }

    pub(in crate::ui) fn begin_note(&mut self, cx: &mut Context<Self>) {
        if let Some(load) = self.command_owner() {
            self.attach_to_notes(load, Piece::Page, cx);
        }
    }

    /// Go to a place named by a note, opening its file when needed.
    pub(in crate::ui) fn jump_from_notes(
        &mut self,
        place: Place,
        spot: Spot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.notes.jump.cancel();
        let state = self.player.state();
        if self
            .current_media()
            .is_some_and(|target| target.media == place.key)
            && self.takes_media()
            && self.player.phase() != Phase::Opening
        {
            let landing = jump::landing(spot, state.duration, state.still_image);
            self.land(landing, false, cx);
            return;
        }
        let Some((path, client)) = place.path.clone().zip(self.profile.clone()) else {
            return self.tell_notes("找不到这个文件", "This file is missing", cx);
        };
        if self.modal_open() || self.choosing {
            return self.tell_notes(
                "先关掉播放窗口里的面板",
                "Close the panel in the player first",
                cx,
            );
        }
        let key = place.key;
        let paused = self.player.phase() == Phase::Paused && !state.still_image;
        let ticket = self.notes.jump.start(
            place,
            spot,
            paused,
            self.inputs.slide_revision(),
            self.command_owner(),
        );
        let token = CancelToken::new();
        let work = cx.background_executor().spawn({
            let path = path.clone();
            async move {
                if !path.is_file() {
                    return None;
                }
                Some(crate::library::resolve(&client, path, token).await == Ok(Some(key)))
            }
        });
        cx.spawn_in(window, async move |view, cx| {
            let found = work.await;
            let _ = view.update_in(cx, |view, window, cx| {
                let (inputs, showing) = (view.inputs.slide_revision(), view.command_owner());
                if !view.notes.jump.checked(ticket, inputs, showing) {
                    return;
                }
                match found {
                    Some(true) => {
                        view.prepare_inputs(Selection::Paths(vec![path]), window, cx);
                        view.notes.jump.opening(view.inputs.slide_revision());
                    }
                    Some(false) => {
                        view.notes.jump.cancel();
                        view.land(Landing::Changed, false, cx);
                    }
                    None => {
                        view.notes.jump.cancel();
                        view.tell_notes("找不到这个文件", "This file is missing", cx);
                    }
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

    /// Called before progress is observed, so that this seek counts as the
    /// user's own and the saved position is not restored over it.
    pub(in crate::ui) fn arrive_from_notes(&mut self, load: LoadId, cx: &mut Context<Self>) {
        if !self.notes.jump.awaits(load) || self.player.phase() == Phase::Opening {
            return;
        }
        let state = self.player.state();
        let recorded = self.history.is_some();
        let key = self.current_media().map(|target| target.media);
        if recorded && key.is_none() {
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
            // Without watch history nothing looks the file up while opening.
            // The jump has done so, which lets notes stay attached to it.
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
                let fade = cx.background_executor().timer(Duration::from_millis(1200));
                let task = cx.spawn(async move |view, cx| {
                    fade.await;
                    let _ = view.update(cx, |view, cx| {
                        view.notes.flash = None;
                        cx.notify();
                    });
                });
                self.notes.flash = Some(((x, y), task));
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
            if let Receipt::Applied(command) = receipt
                && let Action::Video(action) = command.action()
            {
                self.photo.turned(action);
            }
        }
    }
}
