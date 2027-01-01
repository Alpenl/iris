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
use futures::channel::oneshot;
use gpui::{
    App, AsyncApp, Context, Div, Entity, EventEmitter, FocusHandle, Focusable, Render,
    ScrollHandle, SharedString, Subscription, Task, Window, div, font, prelude::*, px,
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
    collections::{HashMap, VecDeque},
    time::Duration,
};
use tabs::Tab;
use text::Piece;

const SEARCH_PAUSE: Duration = Duration::from_millis(200);
const NOTICE_TIME: Duration = Duration::from_secs(6);
const BUSY_PAUSE: Duration = Duration::from_millis(500);
const BUSY_TRIES: usize = 10;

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
    folded: [bool; 3],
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
    creating: bool,
    waiting: Waiting,
    pub(super) marks_rev: u64,

    popup: Option<Popup>,
    notice: Option<(SharedString, BannerTone)>,
    /// Background refresh & notice tasks: `[listing, related, mentions, notice]`.
    tasks: [Option<Task<()>>; 4],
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
    let fail = |e| match e {
        SubmitError::Storage(e) => e,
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
            strip: ScrollHandle::new(),
            side: true,
            folded: Default::default(),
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
            creating: false,
            waiting: Default::default(),
            marks_rev: 0,
            popup: None,
            notice: None,
            tasks: Default::default(),
            later: Vec::new(),
            flushes: Vec::new(),
            _subscriptions: subscriptions,
        }
    }

    pub fn show(&mut self, docked: bool, _: &mut Window, cx: &mut Context<Self>) {
        if self.docked != docked {
            (self.docked, self.popup) = (docked, None);
            self.tabs
                .iter()
                .for_each(|t| t.editor.update(cx, |e, cx| e.hide_find(cx)));
        }
        self.refresh_list(Duration::ZERO, cx);
        self.refresh_mentions(cx);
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
        let (style, lbl) = (note_style(a), labels(a));
        for tab in &self.tabs {
            let lbl = lbl.clone();
            tab.editor.update(cx, |e, cx| {
                e.set_style(style.clone(), cx);
                e.set_labels(lbl, cx);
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
            self.refresh_mentions(cx);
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

    pub(in crate::ui) fn apply_piece(&mut self, piece: super::Piece, cx: &mut Context<Self>) {
        use super::Piece as P;
        match piece {
            P::Page(m) => self.begin_note(m, false, cx),
            P::Time(m, at) => self.insert(m, Piece::Time(at), cx),
            P::Frame(m, at, jpg) => self.insert(m, Piece::frame(at, jpg), cx),
            P::Caption(m, at, s) => self.insert(m, Piece::Caption(at, s), cx),
            P::Point(m, x, y) => self.insert(m, Piece::Point(x, y), cx),
            P::Excerpt(s) => self.create_note(NoteTarget::General, text::quote(&s), false, cx),
        }
    }

    pub(super) fn begin_note(&mut self, media: MediaKey, for_insert: bool, cx: &mut Context<Self>) {
        let title = self
            .media
            .as_ref()
            .filter(|open| open.key == Some(media))
            .map(|open| text::heading(&open.title))
            .unwrap_or_default();
        self.create_note(NoteTarget::Media(media), title, for_insert, cx);
    }

    pub(super) fn bump_marks(&mut self) {
        self.marks_rev = self.marks_rev.wrapping_add(1);
    }

    pub(in crate::ui) fn say(
        &mut self,
        msg: impl Into<SharedString>,
        tone: BannerTone,
        cx: &mut Context<Self>,
    ) {
        self.notice = Some((msg.into(), tone));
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
            let own = matches!(tab.target, NoteTarget::Media(k) if k == media);
            tab.reading
                .moments(self.digests.get(&media).map(String::as_str), own)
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
    fn later(
        &mut self,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.later.push(Box::new(act));
        cx.notify();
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

    fn refresh_mentions(&mut self, cx: &mut Context<Self>) {
        self.tasks[2] = self.media.as_ref().and_then(|m| m.key).map(|key| {
            self.run_db(
                cx,
                move |db| store::mentions(db, key),
                |v, found, cx| {
                    if let Ok(rows) = found {
                        v.mentions = rows;
                        cx.notify();
                    }
                },
            )
        });
    }

    fn refresh_related(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.active.and_then(|id| self.tab_mut(id)) else {
            self.related.clear();
            self.tasks[1] = None;
            return;
        };
        let links = tab.reading.media_links().clone();
        if tab.related_sent.as_ref() == Some(&links) {
            return;
        }
        tab.related_sent = Some(links.clone());
        let (id, target) = (tab.id, tab.target.clone());
        self.tasks[1] = Some(self.run_db(
            cx,
            move |db| store::related_links(db, &links, target.clone()),
            move |v, found, cx| {
                if v.active == Some(id)
                    && let Ok(places) = found
                {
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

fn note_style(a: Appearance) -> Style {
    let (t, hs) = (a.tokens(), gpui::Hsla::from);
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
        selection: hs(t.accent).opacity(0.3),
        current_line: hs(t.text).opacity(0.04),
        matched: hs(t.accent).opacity(0.2),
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
                queue.into_iter().for_each(|act| act(view, window, cx))
            });
        }
        let (a, t) = (self.appearance, self.appearance.tokens());
        let main: Div = strip::vcol()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(self.render_strip(window, cx))
            .child(if self.active().is_some() {
                self.render_body(window, cx)
            } else {
                self.render_empty(window, cx)
            })
            .children(self.render_mentions(window, cx))
            .children(self.render_damaged(window, cx))
            .children(self.render_notice(t));
        strip::root_box("notes-view", a)
            .accessibility_id("notes-view")
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::key))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .children((!self.docked && self.side).then(|| self.render_side(window, cx)))
                    .child(main),
            )
            .children(self.render_inserts(window, cx))
            .child(self.render_status(window, cx))
            .children(self.render_popup(window, cx))
    }
}
