//! The GPUI side: state kept between frames and the public handle.
mod element;
mod find_bar;
mod input;
mod keys;
mod layout;
mod mouse;
mod style;

use crate::{
    markdown::Link,
    model::{Kind, Model, Selection},
};
use element::EditorElement;
use find_bar::FindBar;
use gpui::{
    Context, EventEmitter, FocusHandle, Focusable, Pixels, RenderImage, Role, Task, Window, div,
    prelude::*, px,
};
use layout::{Frame, LineCache, Top};
use mouse::Drag;
use std::{cell::RefCell, collections::HashMap, ops::Range, rc::Rc, sync::Arc, time::Duration};

pub use style::{Labels, Style};

const BLINK: Duration = Duration::from_millis(530);

/// Finds host links in one line, for example `[00:12:41]`.
pub type FindLinks = Rc<dyn Fn(&str) -> Vec<Link>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorEvent {
    /// Text was committed. Read it with [`Editor::committed_text`].
    Changed,
    /// The reader clicked a link.
    Link(String),
    /// An edit was refused because the text would pass the size limit.
    Full,
    /// Enter in a one-line editor.
    Submit { back: bool },
    /// Escape with nothing left to dismiss.
    Cancel,
}

pub struct Editor {
    model: Model,
    style: Style,
    labels: Labels,
    focus: FocusHandle,
    find_links: Option<FindLinks>,
    pictures: HashMap<String, Arc<RenderImage>>,
    find_bar: Option<FindBar>,
    last_query: String,
    top: Top,
    left: Pixels,
    wrap: Pixels,
    reveal: bool,
    frame: Option<Frame>,
    cache: RefCell<LineCache>,
    drag: Option<Drag>,
    caret_on: bool,
    blink: Option<Task<()>>,
    notify_input: bool,
    notify_selection: bool,
}

impl EventEmitter<EditorEvent> for Editor {}

impl Focusable for Editor {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Editor {
    pub fn new(style: Style, labels: Labels, cx: &mut Context<Self>) -> Self {
        Self::with(true, style, labels, cx)
    }
    /// A field without line breaks. Enter emits [`EditorEvent::Submit`].
    pub fn single_line(style: Style, labels: Labels, cx: &mut Context<Self>) -> Self {
        Self::with(false, style, labels, cx)
    }
    pub fn text(&self) -> &str {
        &self.model.text
    }
    /// Match the durable revision even during native input composition.
    pub fn committed_text(&self) -> std::borrow::Cow<'_, str> {
        self.model.committed_text()
    }
    pub fn is_composing(&self) -> bool {
        !self.model.marks.is_empty()
    }
    pub fn revision(&self) -> u64 {
        self.model.revision
    }
    pub fn selections(&self) -> &[Selection] {
        &self.model.selections
    }
    pub fn caret(&self) -> usize {
        self.model.primary().head
    }
    pub fn line(&self) -> usize {
        self.model.line_of(self.caret()) + 1
    }
    pub(super) fn clear_cache(&self) {
        *self.cache.borrow_mut() = LineCache::default();
    }
    pub fn set_limit(&mut self, bytes: usize) {
        self.model.limit = bytes;
    }
    /// Insert at every caret, for example a time from the player.
    pub fn insert(&mut self, text: &str, cx: &mut Context<Self>) {
        self.edit_in(None, cx, |m| m.insert(text, Kind::Other));
    }
    /// Select a byte range and scroll to it.
    pub fn select(&mut self, sel: Selection, cx: &mut Context<Self>) {
        self.step_in(None, cx, |m| m.select_one(sel));
    }

    fn with(multiline: bool, style: Style, labels: Labels, cx: &mut Context<Self>) -> Self {
        Self {
            model: Model::new(multiline),
            style,
            labels,
            focus: cx.focus_handle(),
            find_links: None,
            pictures: HashMap::new(),
            find_bar: None,
            last_query: String::new(),
            top: Top::default(),
            left: px(0.),
            wrap: px(600.),
            reveal: false,
            frame: None,
            cache: RefCell::new(LineCache::default()),
            drag: None,
            caret_on: true,
            blink: None,
            notify_input: false,
            notify_selection: false,
        }
    }

    fn refresh(&self, cx: &mut Context<Self>) {
        self.clear_cache();
        cx.notify();
    }

    /// Open another text. The undo history starts over.
    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.model.load(text);
        self.top = Top::default();
        self.left = px(0.);
        self.drag = None;
        self.refresh(cx);
    }

    pub fn set_style(&mut self, style: Style, cx: &mut Context<Self>) {
        if self.style != style {
            if let Some(bar) = &self.find_bar {
                bar.set_style(&style, cx);
            }
            self.style = style;
            self.refresh(cx);
        }
    }

    /// The open find bar would keep its old wording, so it closes.
    pub fn set_labels(&mut self, labels: Labels, cx: &mut Context<Self>) {
        if self.labels != labels {
            self.labels = labels;
            self.hide_find(cx);
        }
    }

    /// Call this before the editor moves to another window: the find bar belongs to one window.
    pub fn hide_find(&mut self, cx: &mut Context<Self>) {
        if !self.model.find.query().is_empty() {
            self.last_query = self.model.find.query().to_owned();
            self.model.set_query("");
        }
        self.find_bar = None;
        cx.notify();
    }

    pub fn set_find_links(&mut self, find: FindLinks, cx: &mut Context<Self>) {
        self.find_links = Some(find);
        self.refresh(cx);
    }

    /// Draw links to these targets as their label only.
    pub fn conceal(&mut self, which: Rc<dyn Fn(&str) -> bool>, cx: &mut Context<Self>) {
        self.model.conceal = Some(which);
        self.model.search();
        self.refresh(cx);
    }

    /// Drawn in place of a line that holds only a concealed picture link.
    pub fn set_pictures(
        &mut self,
        pics: HashMap<String, Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) {
        self.pictures = pics;
        self.refresh(cx);
    }

    /// Change part of the text and leave the carets where they are.
    pub fn replace(&mut self, r: Range<usize>, text: &str, cx: &mut Context<Self>) {
        if self.model.text.get(r.clone()).is_some() {
            let clean = self.model.clean(text);
            self.edit_in(None, cx, |m| m.apply(vec![(r, clean)], None, Kind::Other));
        }
    }

    pub(super) fn step(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Model),
    ) {
        self.step_in(Some(w), cx, f);
    }

    fn step_in(
        &mut self,
        w: Option<&mut Window>,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Model),
    ) {
        self.edit_in(w, cx, |m| {
            f(m);
            true
        });
    }

    fn edit(&mut self, w: &mut Window, cx: &mut Context<Self>, f: impl FnOnce(&mut Model) -> bool) {
        self.edit_in(Some(w), cx, f);
    }

    fn edit_in(
        &mut self,
        w: Option<&mut Window>,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Model) -> bool,
    ) {
        let rev = self.model.revision;
        let marked = !self.model.marks.is_empty();
        if !f(&mut self.model) {
            cx.emit(EditorEvent::Full);
        }
        if marked || !self.model.marks.is_empty() || self.model.revision != rev {
            if let Some(w) = w.as_deref() {
                self.notify_input = false;
                w.notify_text_input_changed(&self.focus);
            } else {
                self.notify_input = true;
            }
        }
        if self.model.revision != rev {
            cx.emit(EditorEvent::Changed);
        }
        self.moved_in(w, cx);
    }

    fn moved(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.moved_in(Some(w), cx);
    }

    fn moved_in(&mut self, w: Option<&mut Window>, cx: &mut Context<Self>) {
        self.reveal = true;
        self.caret_on = true;
        self.blink = None;
        if let Some(w) = w {
            self.notify_selection = false;
            w.notify_text_selection_changed(&self.focus);
        } else {
            self.notify_selection = true;
        }
        cx.notify();
    }

    fn sync_blink(&mut self, active: bool, cx: &mut Context<Self>) {
        if !active {
            self.blink = None;
        } else if self.blink.is_none() {
            self.caret_on = true;
            self.blink = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(BLINK).await;
                    let ok = this.update(cx, |e, cx| {
                        e.caret_on = !e.caret_on;
                        cx.notify();
                    });
                    if ok.is_err() {
                        break;
                    }
                }
            }));
        }
    }
}

impl Render for Editor {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.notify_input) {
            w.notify_text_input_changed(&self.focus);
        }
        if std::mem::take(&mut self.notify_selection) {
            w.notify_text_selection_changed(&self.focus);
        }
        let multi = self.model.multiline;
        let role = if multi {
            Role::MultilineTextInput
        } else {
            Role::TextInput
        };
        let elem = EditorElement {
            editor: cx.entity(),
        };
        let body = div()
            .id("text")
            .role(role)
            .aria_label(self.labels.editor.clone())
            .w_full()
            .flex_1()
            .min_h_0()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .child(elem);
        let root = div().flex().flex_col().w_full();
        let root = if multi {
            root.h_full().bg(self.style.background)
        } else {
            root.h(self.style.line_height)
        };
        root.children(self.find_bar.as_ref().map(|b| b.render(self, cx)))
            .child(body)
    }
}
