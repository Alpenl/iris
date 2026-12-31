//! Shortcuts. Keys not handled here go on to the host and the input method.
use super::{Editor, EditorEvent};
use crate::model::{Motion, Selection};
use gpui::{ClipboardItem, Context, KeyDownEvent, Window};

impl Editor {
    pub(super) fn key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The input method owns every key until it finishes.
        if !self.model.marks().is_empty() {
            return;
        }
        if self.handle(event, window, cx) {
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    fn handle(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mods = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        let mac = cx.platform_info().is_mac();
        let (main, alt, shift) = (mods.secondary(cx), mods.alt, mods.shift);
        let by_word = if mac { alt && !main } else { main && !alt };
        let lines = self.model.multiline;

        match key {
            "left" | "right" => {
                let right = key == "right";
                if mac && main {
                    self.go_row_edge(right, shift, window, cx);
                } else {
                    let motion = match (by_word, right) {
                        (true, true) => Motion::WordRight,
                        (true, false) => Motion::WordLeft,
                        (false, true) => Motion::Right,
                        (false, false) => Motion::Left,
                    };
                    self.model.go(motion, shift);
                    self.moved(window, cx);
                }
            }
            "home" | "end" => {
                let end = key == "end";
                if main {
                    self.model
                        .go(if end { Motion::End } else { Motion::Start }, shift);
                    self.moved(window, cx);
                } else {
                    self.go_row_edge(end, shift, window, cx);
                }
            }
            "up" | "down" if lines => {
                let down = key == "down";
                if main && alt {
                    self.add_caret(down, window, cx);
                } else if alt && shift {
                    self.edit(window, cx, |m| m.duplicate_lines());
                } else if alt {
                    self.edit(window, cx, |m| m.move_lines(down));
                } else if main && mac {
                    self.model
                        .go(if down { Motion::End } else { Motion::Start }, shift);
                    self.moved(window, cx);
                } else {
                    self.by_rows(if down { 1 } else { -1 }, shift, window, cx);
                }
            }
            "pageup" | "pagedown" if lines => {
                let page = self.frame.as_ref().map_or(1, |frame| {
                    (frame.bounds.size.height / self.style.line_height) as isize - 2
                });
                let rows = if key == "pagedown" {
                    page.max(1)
                } else {
                    -page.max(1)
                };
                self.by_rows(rows, shift, window, cx);
            }
            "backspace" | "delete" => {
                let forward = key == "delete";
                if mac && main {
                    let targets = self.edges(forward, window);
                    self.edit(window, cx, |m| {
                        m.delete_to(|_, at| {
                            targets
                                .iter()
                                .find(|(from, _)| *from == at)
                                .map_or(at, |t| t.1)
                        })
                    });
                } else {
                    let motion = match (by_word, forward) {
                        (true, true) => Motion::WordRight,
                        (true, false) => Motion::WordLeft,
                        (false, true) => Motion::Right,
                        (false, false) => Motion::Left,
                    };
                    self.edit(window, cx, |m| m.delete(motion));
                }
            }
            "enter" if !lines => cx.emit(EditorEvent::Submit { back: shift }),
            "enter" if !main && !alt => self.edit(window, cx, |m| m.newline()),
            "tab" if lines && !main && !alt && !mods.control => {
                self.edit(window, cx, |m| if shift { m.outdent() } else { m.indent() });
            }
            "escape" => {
                if self.find_bar.is_some() {
                    self.close_find(window, cx);
                } else if self.model.selections().len() > 1 {
                    let keep = self.model.primary();
                    self.model.select_one(keep);
                    self.moved(window, cx);
                } else if lines && !self.model.primary().is_empty() {
                    let head = self.model.primary().head;
                    self.model.select_one(Selection::caret(head));
                    self.moved(window, cx);
                } else {
                    cx.emit(EditorEvent::Cancel);
                    return false;
                }
            }
            "a" if mac && mods.control => self.go_row_edge(false, shift, window, cx),
            "e" if mac && mods.control => self.go_row_edge(true, shift, window, cx),
            _ if main => return self.command(key, alt, shift, window, cx),
            _ => return false,
        }
        true
    }

    fn command(
        &mut self,
        key: &str,
        alt: bool,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let lines = self.model.multiline;
        let mac = cx.platform_info().is_mac();
        match (key, alt, shift) {
            ("a", false, false) => {
                self.model.select_all();
                self.moved(window, cx);
                self.reveal = false;
            }
            ("c", false, false) => self.copy(cx),
            ("x", false, false) => {
                self.copy(cx);
                self.edit(window, cx, |m| {
                    if m.copied().is_empty() {
                        m.delete_lines()
                    } else {
                        m.delete(Motion::Left)
                    }
                });
            }
            ("v", false, _) => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.edit(window, cx, |m| m.paste(&text));
                }
            }
            ("z", false, _) | ("y", false, false) => {
                let redo = shift || key == "y";
                self.edit(window, cx, |m| {
                    if redo {
                        m.redo()
                    } else {
                        m.undo()
                    };
                    true
                });
            }
            _ if !lines => return false,
            ("d", false, false) => {
                self.model.select_next();
                self.moved(window, cx);
            }
            ("l", false, true) => {
                self.model.select_every();
                self.moved(window, cx);
                self.reveal = false;
            }
            ("l", false, false) => {
                self.model.select_lines();
                self.moved(window, cx);
            }
            ("k", false, true) => self.edit(window, cx, |m| m.delete_lines()),
            ("b", false, false) => self.edit(window, cx, |m| m.toggle_wrap("**")),
            ("i", false, false) => self.edit(window, cx, |m| m.toggle_wrap("*")),
            ("]", false, false) => self.edit(window, cx, |m| m.indent()),
            ("[", false, false) => self.edit(window, cx, |m| m.outdent()),
            ("[" | "]", true, false) => {
                let line = self.model.line_of(self.model.primary().head);
                if self.model.is_folded(line) == (key == "]") {
                    self.model.toggle_fold(line);
                    self.moved(window, cx);
                }
            }
            ("f", _, false) => self.open_find(window, cx),
            ("h", false, false) if !mac => self.open_find(window, cx),
            ("g", false, _) if self.find_bar.is_some() => self.step_find(shift, window, cx),
            _ => return false,
        }
        true
    }

    /// Without a selection, copy the caret's whole line.
    fn copy(&self, cx: &mut Context<Self>) {
        let mut text = self.model.copied();
        if text.is_empty() {
            if !self.model.multiline {
                return;
            }
            let line = self.model.line_of(self.model.primary().head);
            text = format!("{}\n", self.model.line(line));
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    fn edges(&self, end: bool, window: &Window) -> Vec<(usize, usize)> {
        self.model
            .selections()
            .iter()
            .map(|s| (s.head, self.row_edge(s.head, end, window)))
            .collect()
    }

    fn go_row_edge(
        &mut self,
        end: bool,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let heads = self.edges(end, window);
        self.put(
            heads.into_iter().map(|(_, to)| Selection::caret(to)),
            extend,
        );
        self.moved(window, cx);
    }

    fn by_rows(&mut self, rows: isize, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        let heads: Vec<Selection> = self
            .model
            .selections()
            .iter()
            .map(|s| self.vertical(s, rows, window))
            .collect();
        self.put(heads.into_iter(), extend);
        self.moved(window, cx);
    }

    fn put(&mut self, heads: impl Iterator<Item = Selection>, extend: bool) {
        let primary = self.model.primary();
        let old = self.model.selections();
        let index = old.iter().position(|s| *s == primary).unwrap_or(0);
        let next = old
            .iter()
            .zip(heads)
            .map(|(s, mut head)| {
                if extend {
                    head.anchor = s.anchor;
                }
                head
            })
            .collect();
        self.model.select(next, index);
    }

    /// One more caret above the first or below the last.
    fn add_caret(&mut self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        let mut all = self.model.selections().to_vec();
        let edge = if down { all.last() } else { all.first() };
        if let Some(edge) = edge.copied() {
            let next = self.vertical(&edge, if down { 1 } else { -1 }, window);
            // At the first or last row the caret has nowhere to go.
            if next.goal.is_some() {
                all.push(next);
                let primary = all.len() - 1;
                self.model.select(all, primary);
            }
        }
        self.moved(window, cx);
    }
}
