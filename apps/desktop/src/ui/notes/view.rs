//! Tabs, the side list, the split and the status line.
use super::{Media, NotesEvent};
use crate::{profile::ProfileClient, ui::kit::Appearance};
use gpui::{Context, Entity, EventEmitter, Render, Task, Window, div, prelude::*};
use iris_app::resume::MediaKey;
use std::time::Duration;

pub(in crate::ui) struct NotesView {
    profile: ProfileClient,
    appearance: Appearance,
    docked: bool,
    media: Option<Media>,
}

impl EventEmitter<NotesEvent> for NotesView {}

impl NotesView {
    /// Holds nothing tied to one window, since it moves between two.
    pub fn new(profile: ProfileClient, appearance: Appearance, _cx: &mut Context<Self>) -> Self {
        Self {
            profile,
            appearance,
            docked: false,
            media: None,
        }
    }
    /// Read the list again and focus the last open note, or offer a new one.
    pub fn show(&mut self, docked: bool, _window: &mut Window, cx: &mut Context<Self>) {
        self.docked = docked;
        cx.notify();
    }
    pub fn set_appearance(&mut self, appearance: Appearance, cx: &mut Context<Self>) {
        self.appearance = appearance;
        cx.notify();
    }
    /// The host calls this whenever the file in charge changes.
    pub fn set_media(&mut self, media: Option<Media>, cx: &mut Context<Self>) {
        self.media = media;
        cx.notify();
    }
    /// Clock of the player in charge, for the status line. Called at most once a second.
    pub fn set_position(&mut self, _at: Option<Duration>, _cx: &mut Context<Self>) {}
    pub fn insert_time(
        &mut self,
        _media: MediaKey,
        _at: Duration,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }
    pub fn insert_frame(
        &mut self,
        _media: MediaKey,
        _at: Duration,
        _jpeg: Vec<u8>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }
    pub fn insert_caption(
        &mut self,
        _media: MediaKey,
        _at: Duration,
        _text: String,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }
    /// `x` and `y` are fractions of the photo's size.
    pub fn insert_point(
        &mut self,
        _media: MediaKey,
        _x: f32,
        _y: f32,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }
    /// A new note quoting a passage selected in the document viewer.
    pub fn annotate(&mut self, _excerpt: String, _window: &mut Window, _cx: &mut Context<Self>) {}
    /// Take in text that would otherwise be lost, unchanged and without focus.
    pub fn keep(&mut self, _text: String, _cx: &mut Context<Self>) {}
    /// Say why the host could not do what was asked.
    pub fn report(&mut self, _message: &'static str, _cx: &mut Context<Self>) {}
    /// Moments of `media` pointed at by the open note, for the timeline.
    pub fn moments(&self, _media: MediaKey) -> Vec<Duration> {
        Vec::new()
    }
    /// Numbered points on `media` in the open note, for the photo.
    pub fn points(&self, _media: MediaKey) -> Vec<(f32, f32)> {
        Vec::new()
    }
    /// Checkpoint every unsaved tab. The host waits before closing or quitting.
    /// `false` means some text could not be stored; keep the window open.
    pub fn flush(&mut self, _cx: &mut Context<Self>) -> Task<bool> {
        Task::ready(true)
    }
}

impl Render for NotesView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let _ = (&self.profile, &self.media, self.docked);
        div().size_full().bg(self.appearance.tokens().bg)
    }
}

/// The separate window: a title bar around the shared view.
pub(in crate::ui) struct NotesWindow {
    view: Entity<NotesView>,
}

impl NotesWindow {
    pub fn new(view: Entity<NotesView>, _cx: &mut Context<Self>) -> Self {
        Self { view }
    }
}

impl Render for NotesWindow {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.view.clone())
    }
}
