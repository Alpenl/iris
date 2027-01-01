//! Shortcuts. Keys not handled here go on to the host and the input method.
use super::{Editor, EditorEvent};
use crate::model::{Motion, Selection};
use gpui::{ClipboardItem, Context, KeyDownEvent, Window};

const HORIZ: [[Motion; 2]; 2] = [
    [Motion::Left, Motion::Right],
    [Motion::WordLeft, Motion::WordRight],
];

impl Editor {
    pub(super) fn key(&mut self, event: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        // The input method owns every key until it finishes.
        if self.model.marks.is_empty() && self.handle(event, w, cx) {
            w.prevent_default();
            cx.stop_propagation();
        }
    }

    fn handle(&mut self, event: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let mods = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        let mac = cx.platform_info().is_mac();
        let (main, alt, shift) = (mods.secondary(cx), mods.alt, mods.shift);
        let by_word = if mac { alt && !main } else { main && !alt };
        let lines = self.model.multiline;

        match key {
            "left" | "right" | "home" | "end" | "a" | "e"
                if (matches!(key, "left" | "right") && mac && main)
                    || (matches!(key, "home" | "end") && !main)
                    || (matches!(key, "a" | "e") && mac && mods.control) =>
            {
                let end = matches!(key, "right" | "end" | "e");
                self.put(shift, w, cx, |e, s, w| {
                    Selection::caret(e.row_edge(s.head, end, w))
                });
            }
            "left" | "right" => {
                let m = HORIZ[usize::from(by_word)][usize::from(key == "right")];
                self.step(w, cx, |d| d.go(m, shift));
            }
            "home" | "end" => {
                let m = if key == "end" {
                    Motion::End
                } else {
                    Motion::Start
                };
                self.step(w, cx, |d| d.go(m, shift));
            }
            "up" | "down" if lines => {
                let down = key == "down";
                if main && alt {
                    self.add_caret(down, w, cx);
                } else if alt && shift {
                    self.edit(w, cx, |m| m.duplicate_lines());
                } else if alt {
                    self.edit(w, cx, |m| m.move_lines(down));
                } else if main && mac {
                    let m = if down { Motion::End } else { Motion::Start };
                    self.step(w, cx, |d| d.go(m, shift));
                } else {
                    let rows = if down { 1 } else { -1 };
                    self.put(shift, w, cx, |e, s, w| e.vertical(s, rows, w));
                }
            }
            "pageup" | "pagedown" if lines => {
                let lh = self.style.line_height;
                let p = self
                    .frame
                    .as_ref()
                    .map_or(1, |f| (f.bounds.size.height / lh) as isize - 2);
                let rows = if key == "pagedown" {
                    p.max(1)
                } else {
                    -p.max(1)
                };
                self.put(shift, w, cx, |e, s, w| e.vertical(s, rows, w));
            }
            "backspace" | "delete" if mac && main => {
                let end = key == "delete";
                let ts: Vec<_> = self
                    .model
                    .selections
                    .iter()
                    .map(|s| (s.head, self.row_edge(s.head, end, w)))
                    .collect();
                let to = |_: &_, at| ts.iter().find(|(f, _)| *f == at).map_or(at, |t| t.1);
                self.edit(w, cx, |m| m.delete_to(to));
            }
            "backspace" | "delete" => {
                let m = HORIZ[usize::from(by_word)][usize::from(key == "delete")];
                self.edit(w, cx, |d| d.delete(m));
            }
            "enter" if !lines => cx.emit(EditorEvent::Submit { back: shift }),
            "enter" if !main && !alt => self.edit(w, cx, |m| m.newline()),
            "tab" if lines && !main && !alt && !mods.control => {
                self.edit(w, cx, |m| if shift { m.outdent() } else { m.indent() });
            }
            "escape" => {
                if self.find_bar.is_some() {
                    self.close_find(w, cx);
                } else if self.model.selections.len() > 1 {
                    self.step(w, cx, |m| m.select_one(m.primary()));
                } else if lines && !self.model.primary().is_empty() {
                    self.step(w, cx, |m| m.select_one(Selection::caret(m.primary().head)));
                } else {
                    cx.emit(EditorEvent::Cancel);
                    return false;
                }
            }
            _ if main => return self.command(key, alt, shift, w, cx),
            _ => return false,
        }
        true
    }

    fn command(
        &mut self,
        key: &str,
        alt: bool,
        shift: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (lines, mac) = (self.model.multiline, cx.platform_info().is_mac());
        match (key, alt, shift) {
            ("a", false, false) => {
                self.step(w, cx, |m| m.select_all());
                self.reveal = false;
            }
            ("c", false, false) => _ = self.copy(cx),
            ("x", false, false) if self.copy(cx) => self.edit(w, cx, |m| {
                if m.selections.iter().any(|s| !s.is_empty()) {
                    m.delete_selected()
                } else {
                    m.delete_lines()
                }
            }),
            ("x", false, false) => {}
            ("v", false, _) => {
                if let Some(t) = cx.read_from_clipboard().and_then(|i| i.text()) {
                    self.edit(w, cx, |m| m.paste(&t));
                }
            }
            ("z", false, _) | ("y", false, false) => {
                let redo = shift || key == "y";
                self.edit(w, cx, |m| {
                    let _ = if redo { m.redo() } else { m.undo() };
                    true
                });
            }
            _ if !lines => return false,
            ("d", false, false) => self.step(w, cx, |m| m.select_next()),
            ("l", false, true) => {
                self.step(w, cx, |m| m.select_every());
                self.reveal = false;
            }
            ("l", false, false) => self.step(w, cx, |m| m.select_lines()),
            ("k", false, true) => self.edit(w, cx, |m| m.delete_lines()),
            ("b", false, false) => self.edit(w, cx, |m| m.toggle_wrap("**")),
            ("i", false, false) => self.edit(w, cx, |m| m.toggle_wrap("*")),
            ("]", false, false) => self.edit(w, cx, |m| m.indent()),
            ("[", false, false) => self.edit(w, cx, |m| m.outdent()),
            ("[" | "]", true, false) => {
                let line = self.model.line_of(self.model.primary().head);
                if self.model.is_folded(line) == (key == "]") {
                    self.step(w, cx, |m| m.toggle_fold(line));
                }
            }
            ("f", _, false) => self.open_find(w, cx),
            ("h", false, false) if !mac => self.open_find(w, cx),
            ("g", false, _) if self.find_bar.is_some() => self.step_find(shift, w, cx),
            _ => return false,
        }
        true
    }

    fn copy(&self, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.model.copy_text() else {
            return false;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        true
    }

    fn put(
        &mut self,
        extend: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
        step: impl Fn(&Self, &Selection, &Window) -> Selection,
    ) {
        let mut next = Vec::with_capacity(self.model.selections.len());
        for s in &self.model.selections {
            let mut head = step(self, s, w);
            if extend {
                head.anchor = s.anchor;
            }
            next.push(head);
        }
        let p = self.model.primary;
        self.step(w, cx, |m| m.select(next, p));
    }

    fn add_caret(&mut self, down: bool, w: &mut Window, cx: &mut Context<Self>) {
        let mut all = self.model.selections.clone();
        if let Some(&edge) = if down { all.last() } else { all.first() } {
            let next = self.vertical(&edge, if down { 1 } else { -1 }, w);
            if next.goal.is_some() {
                all.push(next);
                let p = all.len() - 1;
                self.model.select(all, p);
            }
        }
        self.moved(w, cx);
    }
}
