//! The open note, the list of notes and what lies around them.
mod bottom;
mod files;
mod follow;
mod insert;
mod keep;
mod keys;
mod parts;
mod pictures;
mod popup;
mod progress;
mod side;
mod split;
mod tabs;
#[cfg(test)]
pub(in crate::ui::notes) mod tests;
mod text;
mod window;

#[cfg(test)]
pub(in crate::ui) use tests::bench_run;
pub(in crate::ui) use text::cursor_index;
pub(in crate::ui) use window::NotesWindow;

use super::{
    Media, NotesEvent, Place,
    store::{self, Listing, Row},
};
use crate::{
    profile::{ProfileClient, SubmitError},
    ui::kit::{Appearance, BannerTone},
};
use gpui::{
    App, AsyncApp, Bounds, Context, Entity, EventEmitter, FocusHandle, Focusable, Pixels, Render,
    SharedString, Subscription, Task, Window, div, font, prelude::*, px,
};
use insert::Insertion;
use iris_app::resume::MediaKey;
use iris_data::db::{Database, DbError};
use iris_editor::{Editor, EditorEvent, Labels, Style};
use iris_plugin_host::highlights::NoteTarget;
use keep::Waiting;
use pictures::Pictures;
use popup::Popup;
use std::{
    cell::Cell,
    collections::{HashMap, VecDeque},
    rc::Rc,
    time::Duration,
};
use tabs::{FlushWaiter, Tab};
use text::Piece;

/// The widest the text gets in a window of its own.
const MEASURE: f32 = 680.;
/// A narrower window shows the list in the place of the text.
const WIDE: f32 = 720.;
const SEARCH_PAUSE: Duration = Duration::from_millis(200);
const NOTICE_TIME: Duration = Duration::from_secs(6);
const BUSY_PAUSE: Duration = Duration::from_millis(500);
const BUSY_TRIES: usize = 10;

pub(in crate::ui) struct NotesView {
    profile: ProfileClient,
    appearance: Appearance,
    docked: bool,
    /// Another player in front does not take over these notes.
    fixed: bool,
    media: Option<Media>,
    position: Option<Duration>,
    focus: FocusHandle,

    tabs: Vec<Tab>,
    active: Option<u64>,
    next_tab: u64,
    opening: Option<Task<()>>,
    /// The list lies over the text. Only where both do not fit.
    browsing: bool,
    /// The search field was asked for.
    finding: bool,
    /// Where the view lies in its window.
    area: Rc<Cell<Bounds<Pixels>>>,

    search: Entity<Editor>,
    listing: Listing,
    related: Vec<Place>,
    mentions: Vec<Row>,

    split: bool,
    ratio: f32,
    pictures: Pictures,

    insertions: VecDeque<Insertion>,
    digests: HashMap<MediaKey, String>,
    digest_task: Option<(MediaKey, Task<()>)>,
    creating_for_insert: bool,
    creating_notes: usize,
    waiting: Waiting,
    content_version: u64,
    pub(super) marks_rev: u64,

    popup: Option<Popup>,
    notice: Option<(SharedString, BannerTone)>,
    /// Background refresh & notice tasks: `[listing, related, mentions, notice]`.
    tasks: [Option<Task<()>>; 4],
    pending_focus: bool,
    flushes: Vec<FlushWaiter>,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<NotesEvent> for NotesView {}

impl Focusable for NotesView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn submit_error(error: SubmitError) -> DbError {
    match error {
        SubmitError::Storage(e) => e,
        SubmitError::Busy => DbError::Busy,
        SubmitError::Disabled => DbError::ReadOnly,
        SubmitError::Closed | SubmitError::Worker => DbError::Storage,
    }
}

async fn ask_once<T: Send + 'static>(
    profile: &ProfileClient,
    job: impl FnOnce(&mut Database<'_>) -> store::Result<T> + Send + 'static,
) -> store::Result<T> {
    let pending = profile.submit_wait(job).await.map_err(submit_error)?;
    pending.recv().await.map_err(submit_error)?
}

async fn ask<T: Send + 'static>(
    profile: &ProfileClient,
    cx: &AsyncApp,
    job: impl Fn(&mut Database<'_>) -> store::Result<T> + Clone + Send + 'static,
) -> store::Result<T> {
    attempt(profile, job, || cx.background_executor().timer(BUSY_PAUSE)).await
}

async fn attempt<T: Send + 'static, W: Future>(
    profile: &ProfileClient,
    job: impl Fn(&mut Database<'_>) -> store::Result<T> + Clone + Send + 'static,
    pause: impl Fn() -> W,
) -> store::Result<T> {
    let mut tries = 0;
    loop {
        let pending = profile
            .submit_wait(job.clone())
            .await
            .map_err(submit_error)?;
        match pending.recv().await.map_err(submit_error)? {
            Err(DbError::Busy) if tries < BUSY_TRIES => {
                tries += 1;
                pause().await;
            }
            result => return result,
        }
    }
}

impl NotesView {
    pub fn new(profile: ProfileClient, appearance: Appearance, cx: &mut Context<Self>) -> Self {
        let search = cx
            .new(|cx| Editor::single_line(search_style(appearance), search_labels(appearance), cx));
        let subscriptions = [
            cx.subscribe(&search, |v, search, event, cx| match event {
                EditorEvent::Changed => v.refresh_list(SEARCH_PAUSE, cx),
                EditorEvent::Submit { .. } => {
                    if let Some(row) = v.listing.rows.first() {
                        v.open(row.key, cx);
                    }
                }
                EditorEvent::Cancel => {
                    v.finding = false;
                    if !search.read(cx).text().is_empty() {
                        search.update(cx, |s, cx| s.set_text("", cx));
                        v.refresh_list(Duration::ZERO, cx);
                    }
                    v.focus_editor(cx);
                }
                EditorEvent::Link(_) | EditorEvent::Full => {}
            }),
            cx.on_release(|v, cx| v.pictures.clear(cx)),
        ];
        Self {
            profile,
            appearance,
            docked: false,
            fixed: false,
            media: None,
            position: None,
            focus: cx.focus_handle(),
            tabs: Vec::new(),
            active: None,
            next_tab: 0,
            opening: None,
            browsing: false,
            finding: false,
            area: Default::default(),
            search,
            listing: Default::default(),
            related: Vec::new(),
            mentions: Vec::new(),
            split: false,
            ratio: 0.5,
            pictures: Default::default(),
            insertions: VecDeque::new(),
            digests: HashMap::new(),
            digest_task: None,
            creating_for_insert: false,
            creating_notes: 0,
            waiting: Default::default(),
            content_version: 0,
            marks_rev: 0,
            popup: None,
            notice: None,
            tasks: Default::default(),
            pending_focus: false,
            flushes: Vec::new(),
            _subscriptions: subscriptions,
        }
    }

    pub fn show(&mut self, docked: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.docked != docked {
            self.docked = docked;
            self.popup = None;
            let style = note_style(self.appearance, docked);
            for tab in &self.tabs {
                tab.editor.update(cx, |e, cx| {
                    e.hide_find(cx);
                    e.set_style(style.clone(), cx);
                });
            }
        }
        self.run_pending(window, cx);
        self.refresh_list(Duration::ZERO, cx);
        self.refresh_mentions(true, cx);
        self.focus_editor(cx);
    }

    pub fn set_appearance(&mut self, a: Appearance, cx: &mut Context<Self>) {
        if self.appearance == a {
            return;
        }
        self.appearance = a;
        self.search.update(cx, |s, cx| {
            s.set_style(search_style(a), cx);
            s.set_labels(search_labels(a), cx);
        });
        let docked = self.docked;
        for tab in &self.tabs {
            tab.editor.update(cx, |e, cx| {
                e.set_style(note_style(a, docked), cx);
                e.set_labels(labels(a), cx);
            });
        }
        cx.notify();
    }

    pub fn set_fixed(&mut self, fixed: bool, cx: &mut Context<Self>) {
        self.fixed = fixed;
        cx.notify();
    }

    pub fn set_media(&mut self, media: Option<Media>, cx: &mut Context<Self>) {
        let key = media.as_ref().and_then(|m| m.key);
        let changed = key != self.media.as_ref().and_then(|m| m.key);
        self.media = media;
        if changed {
            self.position = None;
            self.mentions.clear();
            self.refresh_mentions(true, cx);
            if let Some(key) = key {
                self.read_digest(key, cx);
            }
        }
        cx.notify();
    }

    pub fn set_position(&mut self, at: Option<Duration>, cx: &mut Context<Self>) {
        if self.position != at {
            self.position = at;
            cx.notify();
        }
    }

    pub(in crate::ui) fn content_version(&self) -> u64 {
        self.content_version
    }

    pub(super) fn bump_content(&mut self) {
        self.content_version = self.content_version.wrapping_add(1);
    }

    pub(in crate::ui) fn apply_piece(&mut self, piece: super::Piece, cx: &mut Context<Self>) {
        self.bump_content();
        match piece {
            super::Piece::Page(media) => self.begin_note(media, None, false, cx),
            super::Piece::Time(media, at) => self.insert(media, Piece::Time(at), cx),
            super::Piece::Frame(media, at, jpeg) => self.insert(media, Piece::frame(at, jpeg), cx),
            super::Piece::Caption(media, at, text) => {
                self.insert(media, Piece::Caption(at, text), cx)
            }
            super::Piece::Point(media, x, y) => self.insert(media, Piece::Point(x, y), cx),
            super::Piece::Excerpt(excerpt) => {
                self.create_note(NoteTarget::General, text::quote(&excerpt), false, cx)
            }
        }
    }

    pub(super) fn media_heading(&self, media: MediaKey) -> String {
        self.media
            .as_ref()
            .filter(|open| open.key == Some(media))
            .map(|open| text::heading(&open.title))
            .unwrap_or_default()
    }

    pub(super) fn begin_note(
        &mut self,
        media: MediaKey,
        title: Option<String>,
        for_insert: bool,
        cx: &mut Context<Self>,
    ) {
        let title = title.unwrap_or_else(|| self.media_heading(media));
        self.create_note(NoteTarget::Media(media), title, for_insert, cx);
    }

    pub(super) fn bump_marks(&mut self) {
        self.marks_rev = self.marks_rev.wrapping_add(1);
    }

    pub(in crate::ui) fn say(
        &mut self,
        message: impl Into<SharedString>,
        tone: BannerTone,
        cx: &mut Context<Self>,
    ) {
        self.notice = Some((message.into(), tone));
        self.tasks[3] = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_TIME).await;
            let _ = this.update(cx, |v, cx| {
                v.notice = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub fn moments(&self, media: MediaKey) -> Vec<Duration> {
        self.active().map_or_else(Vec::new, |tab| {
            tab.reading.moments(
                self.digests.get(&media).map(String::as_str),
                matches!(tab.target, NoteTarget::Media(k) if k == media),
            )
        })
    }

    pub fn points(&self, media: MediaKey) -> Vec<(f32, f32)> {
        self.active()
            .zip(self.digests.get(&media))
            .map_or_else(Vec::new, |(tab, digest)| tab.reading.points(digest))
    }

    fn warn(&mut self, msg: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.say(msg, BannerTone::Danger, cx);
    }

    pub(in crate::ui) fn warn_l(
        &mut self,
        zh: &'static str,
        en: &'static str,
        cx: &mut Context<Self>,
    ) {
        self.say(self.appearance.label(zh, en), BannerTone::Danger, cx);
    }

    fn tell(&mut self, zh: &'static str, en: &'static str, cx: &mut Context<Self>) {
        self.say(self.appearance.label(zh, en), BannerTone::Info, cx);
    }

    pub(super) fn request_focus(&mut self, cx: &mut Context<Self>) {
        self.pending_focus = true;
        cx.emit(NotesEvent::WindowWork);
        cx.notify();
    }

    pub(in crate::ui) fn run_pending(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.pending_focus) {
            let focus = self
                .active()
                .map_or_else(|| self.focus.clone(), |t| t.editor.focus_handle(cx));
            window.focus(&focus, cx);
        }
    }

    pub(super) fn run_db<T: Send + 'static>(
        &self,
        cx: &mut Context<Self>,
        job: impl Fn(&mut Database<'_>) -> store::Result<T> + Clone + Send + 'static,
        then: impl FnOnce(&mut Self, store::Result<T>, &mut Context<Self>) + 'static,
    ) -> Task<()> {
        let profile = self.profile.clone();
        cx.spawn(async move |this, cx| {
            let result = ask(&profile, cx, job).await;
            _ = this.update(cx, |v, cx| then(v, result, cx));
        })
    }

    pub(super) fn searching(&self, cx: &App) -> bool {
        !self.search.read(cx).text().trim().is_empty()
    }

    /// A different writer published a note. Keep every editor and its undo
    /// history in place, even when it is editing the newly changed document.
    pub(in crate::ui) fn refresh_history(&mut self, cx: &mut Context<Self>) {
        self.refresh_list(Duration::ZERO, cx);
        self.refresh_mentions(false, cx);
        self.refresh_related(cx);
    }

    fn refresh_list(&mut self, pause: Duration, cx: &mut Context<Self>) {
        let (profile, query) = (
            self.profile.clone(),
            self.search.read(cx).text().trim().to_owned(),
        );
        self.tasks[0] = Some(cx.spawn(async move |this, cx| {
            if !pause.is_zero() {
                cx.background_executor().timer(pause).await;
            }
            let found = ask(&profile, cx, move |db| store::list(db, &query)).await;
            _ = this.update(cx, |v, cx| match found {
                Ok(listing) => {
                    v.listing = listing;
                    cx.notify();
                }
                Err(_) => v.warn_l("读不出笔记列表。", "Could not read the list of notes.", cx),
            });
        }));
    }

    /// `greet` opens the note about the current file when none is open.
    fn refresh_mentions(&mut self, greet: bool, cx: &mut Context<Self>) {
        self.tasks[2] = self.media.as_ref().and_then(|m| m.key).map(|key| {
            self.run_db(
                cx,
                move |db| store::mentions(db, key),
                move |v, found, cx| {
                    if let Ok(rows) = found {
                        v.mentions = rows;
                        if greet
                            && v.active.is_none()
                            && !v.browsing
                            && let Some(row) = v.mentions.first()
                        {
                            v.open(row.key, cx);
                        }
                        cx.notify();
                    }
                },
            )
        });
    }

    fn refresh_related(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.active() else {
            self.related.clear();
            self.tasks[1] = None;
            return;
        };
        let (target, links) = (tab.target.clone(), tab.reading.media_links().clone());
        self.tasks[1] = Some(self.run_db(
            cx,
            move |db| store::related_links(db, &links, target.clone()),
            |v, found, cx| {
                if let Ok(places) = found {
                    v.related = places;
                    cx.notify();
                }
            },
        ));
    }
}

fn labels(a: Appearance) -> Labels {
    if a.english() {
        Labels::english()
    } else {
        Labels::chinese()
    }
}

fn search_labels(a: Appearance) -> Labels {
    Labels {
        editor: a.label("搜索笔记", "Search notes").into(),
        ..labels(a)
    }
}

/// The column sets its text a little smaller than a window of its own.
fn note_style(a: Appearance, docked: bool) -> Style {
    let t = a.tokens();
    let scale = f32::from(t.text_md) / 13.;
    let (size, line, heading) = if docked {
        (15., 25., 1.3)
    } else {
        (17., 29., 32. / 17.)
    };
    Style {
        font: font(a.strong_font_name().to_owned()),
        ui_font: font(a.ui_font_name().to_owned()),
        code_font: font(a.mono_font_name().to_owned()),
        size: px(size * scale),
        line_height: px((line * scale).round()),
        line_numbers: false,
        heading,
        measure: (!docked).then(|| px(MEASURE * scale)),
        background: t.bg.into(),
        raised: t.surface_raised.into(),
        border: t.line.into(),
        text: t.text.into(),
        dim: t.text_dim.into(),
        code: t.text_muted.into(),
        link: t.accent.into(),
        caret: t.accent.into(),
        selection: gpui::Hsla::from(t.accent).opacity(0.3),
        current_line: gpui::transparent_black(),
        matched: gpui::Hsla::from(t.accent).opacity(0.2),
    }
}

fn search_style(a: Appearance) -> Style {
    let t = a.tokens();
    Style {
        size: t.text_md,
        line_height: px((f32::from(t.text_md) * 1.5).round()),
        ..note_style(a, true)
    }
}

impl Render for NotesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (a, t) = (self.appearance, self.appearance.tokens());
        let room = window.viewport_size().width / t.ui_scale.max(1.);
        let wide = !self.docked && room >= px(WIDE);
        let listed = !wide && (self.browsing || self.active().is_none());
        let area = self.area.clone();
        let main = parts::vcol()
            .flex_1()
            .min_w_0()
            .h_full()
            .children((!self.docked).then(|| self.render_top(wide, window, cx)))
            .map(|el| {
                if listed {
                    el.child(self.render_list(window, cx))
                } else if self.active().is_some() {
                    el.child(self.render_body(window, cx))
                } else {
                    el.child(div().flex_1())
                }
            })
            .children(self.render_damaged(window, cx))
            .children(self.render_notice(t))
            .map(|el| {
                if listed || self.active().is_none() {
                    el.child(self.render_ways(window, cx))
                } else {
                    el.children(self.render_foot(window, cx))
                }
            });
        parts::root_box("notes-view", a)
            .accessibility_id("notes-view")
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::key))
            .child(
                div()
                    .on_children_prepainted(move |bounds, _, _| {
                        if let Some(bounds) = bounds.first() {
                            area.set(*bounds);
                        }
                    })
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .children(wide.then(|| self.render_side(window, cx)))
                    .child(main),
            )
            .children(self.render_popup(window, cx))
    }
}
