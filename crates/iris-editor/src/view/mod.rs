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
    model::{Edit, Kind, Model, Selection},
};
use element::EditorElement;
use find_bar::FindBar;
use gpui::{
    Context, EventEmitter, FocusHandle, Focusable, Pixels, RenderImage, Role, Task, Window, div,
    prelude::*, px,
};
use layout::{Frame, Top};
use mouse::Drag;
use std::{collections::HashMap, ops::Range, rc::Rc, sync::Arc, time::Duration};

pub use style::{Labels, Style};

const BLINK: Duration = Duration::from_millis(530);

/// Finds host links in one line, for example `[00:12:41]`.
pub type FindLinks = Rc<dyn Fn(&str) -> Vec<Link>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorEvent {
    /// The text changed. Read it with [`Editor::text`].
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
    /// By link target.
    pictures: HashMap<String, Arc<RenderImage>>,
    find_bar: Option<FindBar>,
    top: Top,
    /// Sideways scroll. Only one-line editors use it, others wrap.
    left: Pixels,
    /// Width text wraps at, known once the editor has been laid out.
    wrap: Pixels,
    /// Bring the main caret into view on the next frame.
    reveal: bool,
    frame: Option<Frame>,
    drag: Option<Drag>,
    caret_on: bool,
    blink: Option<Task<()>>,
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

    fn with(multiline: bool, style: Style, labels: Labels, cx: &mut Context<Self>) -> Self {
        Self {
            model: Model::new(multiline),
            style,
            labels,
            focus: cx.focus_handle(),
            find_links: None,
            pictures: HashMap::new(),
            find_bar: None,
            top: Top::default(),
            left: px(0.),
            wrap: px(600.),
            reveal: false,
            frame: None,
            drag: None,
            caret_on: true,
            blink: None,
        }
    }

    pub fn text(&self) -> &str {
        self.model.text()
    }

    /// Changes with every edit, so a host can tell whether a save is current.
    pub fn revision(&self) -> u64 {
        self.model.revision
    }

    /// Open another text. The undo history starts over.
    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.model.load(text);
        self.top = Top::default();
        self.left = px(0.);
        self.drag = None;
        cx.notify();
    }

    /// Refuse edits that would make the text longer than this many bytes.
    pub fn set_limit(&mut self, bytes: usize) {
        self.model.limit = bytes;
    }

    pub fn set_style(&mut self, style: Style, cx: &mut Context<Self>) {
        if self.style != style {
            if let Some(bar) = &self.find_bar {
                bar.set_style(&style, cx);
            }
            self.style = style;
            cx.notify();
        }
    }

    /// The open find bar would keep its old wording, so it closes.
    pub fn set_labels(&mut self, labels: Labels, cx: &mut Context<Self>) {
        if self.labels != labels {
            self.labels = labels;
            self.hide_find(cx);
        }
    }

    /// Call this before the editor moves to another window: the find bar
    /// belongs to the one it was opened in.
    pub fn hide_find(&mut self, cx: &mut Context<Self>) {
        self.find_bar = None;
        cx.notify();
    }

    pub fn set_find_links(&mut self, find: FindLinks, cx: &mut Context<Self>) {
        self.find_links = Some(find);
        cx.notify();
    }

    /// Draw links to these targets as their label only. The caret steps over
    /// each one and a delete takes the whole link.
    pub fn conceal(&mut self, which: Rc<dyn Fn(&str) -> bool>, cx: &mut Context<Self>) {
        self.model.conceal = Some(which);
        cx.notify();
    }

    /// Drawn in place of a line that holds only a concealed picture link,
    /// found by the target of that link.
    pub fn set_pictures(
        &mut self,
        pictures: HashMap<String, Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) {
        self.pictures = pictures;
        cx.notify();
    }

    pub fn selections(&self) -> &[Selection] {
        self.model.selections()
    }

    /// Offset of the caret that scrolling follows.
    pub fn caret(&self) -> usize {
        self.model.primary().head
    }

    /// Line of that caret, counted from one.
    pub fn line(&self) -> usize {
        self.model.line_of(self.caret()) + 1
    }

    /// Change part of the text and leave the carets where they are.
    pub fn replace(
        &mut self,
        range: Range<usize>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.model.text().get(range.clone()).is_some() {
            let text = self.model.clean(text);
            self.edit(window, cx, |model| {
                model.apply(vec![Edit { range, text }], Kind::Other)
            });
        }
    }

    /// Insert at every caret, for example a time from the player.
    pub fn insert(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.edit(window, cx, |model| model.insert(text, Kind::Other));
    }

    /// Select a byte range and scroll to it.
    pub fn select(&mut self, selection: Selection, window: &mut Window, cx: &mut Context<Self>) {
        self.model.select_one(selection);
        self.moved(window, cx);
    }

    /// Run an edit and tell everyone who needs to know.
    fn edit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Model) -> bool,
    ) {
        let revision = self.model.revision;
        if !act(&mut self.model) {
            cx.emit(EditorEvent::Full);
        }
        if self.model.revision != revision {
            window.notify_text_input_changed(&self.focus);
            cx.emit(EditorEvent::Changed);
        }
        self.moved(window, cx);
    }

    fn moved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reveal = true;
        self.caret_on = true;
        self.blink = None;
        window.notify_text_selection_changed(&self.focus);
        cx.notify();
    }

    /// Blink only while someone can type here.
    fn sync_blink(&mut self, active: bool, cx: &mut Context<Self>) {
        if !active {
            self.blink = None;
        } else if self.blink.is_none() {
            self.caret_on = true;
            self.blink = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(BLINK).await;
                    let alive = this.update(cx, |editor, cx| {
                        editor.caret_on = !editor.caret_on;
                        cx.notify();
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            }));
        }
    }
}

impl Render for Editor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let multiline = self.model.multiline;
        div()
            .flex()
            .flex_col()
            .w_full()
            .map(|v| {
                if multiline {
                    v.h_full().bg(self.style.background)
                } else {
                    v.h(self.style.line_height)
                }
            })
            .children(self.find_bar.as_ref().map(|bar| bar.render(self, cx)))
            .child(
                div()
                    .id("text")
                    .role(if multiline {
                        Role::MultilineTextInput
                    } else {
                        Role::TextInput
                    })
                    .aria_label(self.labels.editor.clone())
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .track_focus(&self.focus)
                    .on_key_down(cx.listener(Self::key))
                    .child(EditorElement::new(cx.entity())),
            )
    }
}
