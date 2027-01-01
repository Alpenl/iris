//! Tabs, the side list, the split and the status line.
mod bottom;
mod files;
mod follow;
mod insert;
mod keep;
mod keys;
mod pictures;
mod popup;
mod progress;
mod side;
mod split;
mod strip;
mod tabs;
#[cfg(test)]
mod tests;
mod text;
mod window;

pub(in crate::ui) use window::NotesWindow;

use super::{
    Media, NotesEvent, Place,
    preview::Page,
    store::{self, Listing, Row},
};
use crate::{
    profile::{ProfileClient, SubmitError},
    ui::kit::{Appearance, BannerTone},
};
use futures::channel::oneshot;
use gpui::{
    App, AsyncApp, Context, Div, Entity, EventEmitter, FocusHandle, Focusable, Render,
    ScrollHandle, SharedString, Subscription, Task, Window, div, font, prelude::*, px,
};
use insert::Insertion;
use iris_app::resume::MediaKey;
use iris_data::db::{Database, DbError};
use iris_editor::{Editor, EditorEvent, Labels, Style};
use keep::Waiting;
use pictures::Pictures;
use popup::Popup;
use std::{
    collections::{HashMap, VecDeque},
    time::Duration,
};
use tabs::Tab;
use text::Piece;

const SEARCH_PAUSE: Duration = Duration::from_millis(200);
const NOTICE_TIME: Duration = Duration::from_secs(6);
/// How long to wait while another process holds the profile.
const BUSY_PAUSE: Duration = Duration::from_millis(500);
const BUSY_TRIES: usize = 10;

/// Work that needs whichever window shows the view by then.
type Later = Box<dyn FnOnce(&mut NotesView, &mut Window, &mut Context<NotesView>)>;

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
    strip: ScrollHandle,

    side: bool,
    folded: side::Folded,
    search: Entity<Editor>,
    listing: Listing,
    listing_task: Option<Task<()>>,
    related: Vec<Place>,
    related_task: Option<Task<()>>,
    mentions: Vec<Row>,
    mentions_task: Option<Task<()>>,

    split: bool,
    /// Share of the width the editor takes while split.
    ratio: f32,
    page: Page,
    pictures: Pictures,

    insertions: VecDeque<Insertion>,
    digests: HashMap<MediaKey, String>,
    digest_task: Option<Task<()>>,
    creating: bool,
    waiting: Waiting,

    popup: Option<Popup>,
    notice: Option<(SharedString, BannerTone)>,
    notice_task: Option<Task<()>>,
    later: Vec<Later>,
    flushes: Vec<oneshot::Sender<bool>>,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<NotesEvent> for NotesView {}

impl Focusable for NotesView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// Run a job on the profile worker.
async fn ask<T: Send + 'static>(
    profile: &ProfileClient,
    cx: &AsyncApp,
    job: impl Fn(&mut Database<'_>) -> store::Result<T> + Clone + Send + 'static,
) -> store::Result<T> {
    attempt(profile, job, || cx.background_executor().timer(BUSY_PAUSE)).await
}

/// Waits for a free place in the queue and, a few times, for another process
/// to let go of the profile.
async fn attempt<T: Send + 'static, W: Future>(
    profile: &ProfileClient,
    job: impl Fn(&mut Database<'_>) -> store::Result<T> + Clone + Send + 'static,
    pause: impl Fn() -> W,
) -> store::Result<T> {
    let fail = |error| match error {
        SubmitError::Storage(error) => error,
        SubmitError::Busy => DbError::Busy,
        SubmitError::Disabled => DbError::ReadOnly,
        SubmitError::Closed | SubmitError::Worker => DbError::Storage,
    };
    let mut tries = 0;
    loop {
        let pending = profile.submit_wait(job.clone()).await.map_err(fail)?;
        match pending.recv().await.map_err(fail)? {
            Err(DbError::Busy) if tries < BUSY_TRIES => {
                tries += 1;
                pause().await;
            }
            result => return result,
        }
    }
}

impl NotesView {
    /// Holds nothing tied to one window, since it moves between two.
    pub fn new(profile: ProfileClient, appearance: Appearance, cx: &mut Context<Self>) -> Self {
        let search = cx
            .new(|cx| Editor::single_line(search_style(appearance), search_labels(appearance), cx));
        let subscriptions = [
            cx.subscribe(&search, |view, search, event, cx| match event {
                EditorEvent::Changed => view.refresh_list(SEARCH_PAUSE, cx),
                EditorEvent::Submit { .. } => {
                    if let Some(row) = view.listing.rows.first() {
                        view.open(row.key, cx);
                    }
                }
                EditorEvent::Cancel => {
                    if !search.read(cx).text().is_empty() {
                        search.update(cx, |search, cx| search.set_text("", cx));
                        view.refresh_list(Duration::ZERO, cx);
                    }
                    view.focus_editor(cx);
                }
                EditorEvent::Link(_) | EditorEvent::Full => {}
            }),
            cx.on_release(|view, cx| view.pictures.clear(cx)),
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
            strip: ScrollHandle::new(),
            side: true,
            folded: side::Folded::default(),
            search,
            listing: Listing::default(),
            listing_task: None,
            related: Vec::new(),
            related_task: None,
            mentions: Vec::new(),
            mentions_task: None,
            split: false,
            ratio: 0.5,
            page: Page::default(),
            pictures: Pictures::default(),
            insertions: VecDeque::new(),
            digests: HashMap::new(),
            digest_task: None,
            creating: false,
            waiting: Waiting::default(),
            popup: None,
            notice: None,
            notice_task: None,
            later: Vec::new(),
            flushes: Vec::new(),
            _subscriptions: subscriptions,
        }
    }

    /// Read the list again and focus the last open note, or offer a new one.
    pub fn show(&mut self, docked: bool, _window: &mut Window, cx: &mut Context<Self>) {
        if self.docked != docked {
            self.docked = docked;
            self.popup = None;
            for tab in &self.tabs {
                tab.editor.update(cx, |editor, cx| editor.hide_find(cx));
            }
        }
        self.refresh_list(Duration::ZERO, cx);
        self.refresh_mentions(cx);
        self.focus_editor(cx);
    }

    pub fn set_appearance(&mut self, appearance: Appearance, cx: &mut Context<Self>) {
        if self.appearance == appearance {
            return;
        }
        self.appearance = appearance;
        self.search.update(cx, |search, cx| {
            search.set_style(search_style(appearance), cx);
            search.set_labels(search_labels(appearance), cx);
        });
        for tab in &self.tabs {
            tab.editor.update(cx, |editor, cx| {
                editor.set_style(note_style(appearance), cx);
                editor.set_labels(labels(appearance), cx);
            });
        }
        cx.notify();
    }

    /// The host calls this whenever the file in charge changes.
    pub fn set_fixed(&mut self, fixed: bool, cx: &mut Context<Self>) {
        self.fixed = fixed;
        cx.notify();
    }

    pub fn set_media(&mut self, media: Option<Media>, cx: &mut Context<Self>) {
        let key = media.as_ref().and_then(|media| media.key);
        let changed = key != self.media.as_ref().and_then(|media| media.key);
        self.media = media;
        if changed {
            self.position = None;
            self.mentions.clear();
            self.refresh_mentions(cx);
            if let Some(key) = key {
                self.read_digest(key, cx);
            }
        }
        cx.notify();
    }

    /// Clock of the player in charge, for the status line. Called at most once a second.
    pub fn set_position(&mut self, at: Option<Duration>, cx: &mut Context<Self>) {
        if self.position != at {
            self.position = at;
            cx.notify();
        }
    }

    pub fn insert_time(
        &mut self,
        media: MediaKey,
        at: Duration,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.insert(media, Piece::Time(at), cx);
    }

    pub fn insert_frame(
        &mut self,
        media: MediaKey,
        at: Duration,
        jpeg: Vec<u8>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.insert(media, Piece::frame(at, jpeg), cx);
    }

    pub fn insert_caption(
        &mut self,
        media: MediaKey,
        at: Duration,
        text: String,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.insert(media, Piece::Caption(at, text), cx);
    }

    /// `x` and `y` are fractions of the photo's size.
    pub fn insert_point(
        &mut self,
        media: MediaKey,
        x: f32,
        y: f32,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.insert(media, Piece::Point(x, y), cx);
    }

    /// A new note quoting a passage selected in the document viewer.
    pub fn annotate(&mut self, excerpt: String, _window: &mut Window, cx: &mut Context<Self>) {
        self.create(
            iris_plugin_host::highlights::NoteTarget::General,
            text::quote(&excerpt),
            cx,
        );
    }

    /// A new note about the file on show.
    pub fn begin(&mut self, media: MediaKey, cx: &mut Context<Self>) {
        let target = iris_plugin_host::highlights::NoteTarget::Media(media);
        let title = self
            .media
            .as_ref()
            .filter(|open| open.key == Some(media))
            .map(|open| text::heading(&open.title))
            .unwrap_or_default();
        self.create(target, title, cx);
    }

    pub fn inform(&mut self, message: &'static str, cx: &mut Context<Self>) {
        self.tell(message, cx);
    }

    /// Say why the host could not do what was asked.
    pub fn report(&mut self, message: &'static str, cx: &mut Context<Self>) {
        self.warn(message, cx);
    }

    /// Moments of `media` pointed at by the open note, for the timeline.
    pub fn moments(&self, media: MediaKey) -> Vec<Duration> {
        self.active().map_or_else(Vec::new, |tab| {
            let digest = self.digests.get(&media).map(String::as_str);
            tab.reading.moments(digest, tab.media() == Some(media))
        })
    }

    /// Numbered points on `media` in the open note, for the photo.
    pub fn points(&self, media: MediaKey) -> Vec<(f32, f32)> {
        self.active()
            .zip(self.digests.get(&media))
            .map_or_else(Vec::new, |(tab, digest)| tab.reading.points(digest))
    }

    fn say(&mut self, message: impl Into<SharedString>, tone: BannerTone, cx: &mut Context<Self>) {
        self.notice = Some((message.into(), tone));
        self.notice_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_TIME).await;
            let _ = this.update(cx, |view, cx| {
                view.notice = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn warn(&mut self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.say(message, BannerTone::Danger, cx);
    }

    fn tell(&mut self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.say(message, BannerTone::Info, cx);
    }

    fn later(
        &mut self,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.later.push(Box::new(act));
        cx.notify();
    }

    fn refresh_list(&mut self, pause: Duration, cx: &mut Context<Self>) {
        let profile = self.profile.clone();
        let query = self.search.read(cx).text().trim().to_owned();
        self.listing_task = Some(cx.spawn(async move |this, cx| {
            if !pause.is_zero() {
                cx.background_executor().timer(pause).await;
            }
            let found = ask(&profile, cx, move |db| store::list(db, &query)).await;
            let _ = this.update(cx, |view, cx| match found {
                Ok(listing) => {
                    view.listing = listing;
                    cx.notify();
                }
                Err(_) => view.warn(
                    view.appearance
                        .label("读不出笔记列表。", "Could not read the list of notes."),
                    cx,
                ),
            });
        }));
    }

    fn refresh_mentions(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.media.as_ref().and_then(|media| media.key) else {
            self.mentions_task = None;
            return;
        };
        let profile = self.profile.clone();
        self.mentions_task = Some(cx.spawn(async move |this, cx| {
            if let Ok(rows) = ask(&profile, cx, move |db| store::mentions(db, key)).await {
                let _ = this.update(cx, |view, cx| {
                    view.mentions = rows;
                    cx.notify();
                });
            }
        }));
    }

    fn refresh_related(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.active() else {
            self.related.clear();
            self.related_task = None;
            return;
        };
        let (profile, target) = (self.profile.clone(), tab.target.clone());
        let text = tab.editor.read(cx).text().to_owned();
        self.related_task = Some(cx.spawn(async move |this, cx| {
            let found = ask(&profile, cx, move |db| {
                store::related(db, &text, target.clone())
            })
            .await;
            if let Ok(places) = found {
                let _ = this.update(cx, |view, cx| {
                    view.related = places;
                    cx.notify();
                });
            }
        }));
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
        editor: a.label("搜索笔记", "Search notes").to_owned().into(),
        ..labels(a)
    }
}

fn note_style(a: Appearance) -> Style {
    let t = a.tokens();
    let size = f32::from(t.text_md) * 14. / 13.;
    Style {
        font: font(a.mono_font_name().to_owned()),
        ui_font: font(a.ui_font_name().to_owned()),
        size: px(size),
        line_height: px((size * 1.85).round()),
        line_numbers: true,
        background: t.bg.into(),
        raised: t.surface_raised.into(),
        border: t.line.into(),
        text: t.text.into(),
        dim: t.text_dim.into(),
        code: t.text_muted.into(),
        link: t.accent.into(),
        caret: t.accent.into(),
        selection: gpui::Hsla::from(t.accent).opacity(0.3),
        current_line: gpui::Hsla::from(t.text).opacity(0.04),
        matched: gpui::Hsla::from(t.accent).opacity(0.2),
    }
}

fn search_style(a: Appearance) -> Style {
    let t = a.tokens();
    Style {
        font: font(a.ui_font_name().to_owned()),
        size: t.text_sm,
        line_height: px((f32::from(t.text_sm) * 1.5).round()),
        ..note_style(a)
    }
}

impl Render for NotesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.later.is_empty() {
            let queue = std::mem::take(&mut self.later);
            cx.defer_in(window, |view, window, cx| {
                for act in queue {
                    act(view, window, cx);
                }
            });
        }
        let a = self.appearance;
        let t = a.tokens();
        let main: Div = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(self.render_strip(window, cx))
            .child(match self.active() {
                Some(_) => self.render_body(window, cx),
                None => self.render_empty(window, cx),
            })
            .children(
                self.docked
                    .then(|| self.render_mentions(window, cx))
                    .flatten(),
            )
            .children(self.render_damaged(window, cx))
            .children(self.render_notice(t));
        div()
            .id("notes-view")
            .accessibility_id("notes-view")
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::key))
            .size_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(t.bg)
            .text_color(t.text)
            .font_family(SharedString::from(a.ui_font_name().to_owned()))
            .text_size(t.text_md)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .children((!self.docked && self.side).then(|| self.render_side(window, cx)))
                    .child(main),
            )
            .children(
                self.docked
                    .then(|| self.render_inserts(window, cx))
                    .flatten(),
            )
            .child(self.render_status(window, cx))
            .children(self.render_popup(window, cx))
    }
}
