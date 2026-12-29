use super::{
    Action, Citation, Context, Desktop, Edit, FocusHandle, Notes, Page, Request, Window,
    foreground, frames, lines,
};
use gpui::{KeyDownEvent, px};

impl Notes {
    fn dirty(&self, cx: &Context<Desktop>) -> bool {
        if self.page == Page::Interrupted {
            return true;
        }
        let Page::Edit(edit) = self.page else {
            return false;
        };
        let initial = match edit {
            Edit::Line(_, index) => self
                .history
                .document
                .as_ref()
                .and_then(|doc| lines::get(doc.body(), index))
                .unwrap_or_default(),
            _ => "",
        };
        self.field.read(cx).draft.text != initial
    }

    fn escape(&self) -> Action {
        if self.pending.is_some() {
            Action::Stop
        } else if self.discard {
            Action::Keep
        } else if self.page == Page::Browse {
            Action::Close
        } else {
            Action::Back
        }
    }
}

impl Desktop {
    pub(super) fn notes_action(
        &mut self,
        origin: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use Action::*;
        let owner = self.notes_owner();
        let current = self.current_progress();
        let cut = self.note_cut();
        let Some(d) = self.study.notes.as_mut() else {
            return;
        };
        let Some(&(action, _)) = d.controls.iter().find(|(_, f)| f == origin) else {
            return;
        };
        if !foreground(window) || (d.field() && d.field.read(cx).draft.mark.is_some()) {
            return;
        }
        if Some(d.owner) != owner
            || action == Close
            || (action == Discard && d.page == Page::Interrupted)
        {
            let prior = d.prior.upgrade().unwrap_or_else(|| self.focus.clone());
            self.study.notes = None;
            window.focus(&prior, cx);
            cx.notify();
            return;
        }
        let a = d.appearance;
        let selected = d.selection();
        let request = match action {
            Close => return,
            Copy => {
                let text = d.field.read(cx).draft.text.clone();
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                d.show(a.label("已复制输入的文字。", "Input copied."), window, cx);
                return;
            }
            Stop => {
                d.stop();
                d.show(
                    a.label(
                        "已取消排队操作。提交中的操作请核对结果。",
                        "Cancelled queued work. Check any operation already committing.",
                    ),
                    window,
                    cx,
                );
                return;
            }
            Back | Discard | Keep => {
                d.discard = action == Back && d.dirty(cx);
                if !d.discard && action != Keep {
                    if d.page == Page::Frame {
                        d.leave_frame();
                        d.document = cx.focus_handle();
                        d.show("", window, cx);
                        return;
                    }
                    d.leave_originals();
                    if d.page == Page::Issues {
                        d.issues.clear();
                        d.document = cx.focus_handle();
                        d.scroll = gpui::ScrollHandle::new();
                    }
                    d.destination = None;
                    d.excerpt = None;
                    d.page = match d.page {
                        Page::Edit(Edit::Line(_, index)) => Page::Lines(index),
                        Page::Edit(Edit::Quote(link)) if cut == Some(link.cut) => {
                            Page::Links(link.index)
                        }
                        _ => Page::Browse,
                    };
                    d.media = current;
                }
                d.show("", window, cx);
                return;
            }
            Originals => Some(Request::Originals(0)),
            RestoreOriginal => d.originals.as_ref().and_then(|view| view.confirm()),
            Previous | Next if d.page == Page::Originals => d
                .originals
                .as_ref()
                .and_then(|view| view.adjacent(action == Next)),
            Previous | Next => d.history.adjacent(action == Next),
            History => {
                d.media = current;
                Some(Request::List(String::new()))
            }
            Search => {
                d.editing(Page::Search, "", window, cx);
                return;
            }
            New | Media => {
                if action == Media && (d.media.is_none() || d.media != current) {
                    d.show(
                        a.label(
                            "媒体已更换，请刷新历史。",
                            "Media changed. Refresh History.",
                        ),
                        window,
                        cx,
                    );
                    return;
                }
                let media = if action == Media { current } else { None };
                d.editing(Page::Edit(Edit::New(media)), "", window, cx);
                return;
            }
            Append => {
                let Some(to) = selected else { return };
                d.editing(Page::Edit(Edit::Append(to)), "", window, cx);
                return;
            }
            Frames | PreviousFrame | NextFrame => {
                let Some(doc) = d.history.document.as_ref() else {
                    return;
                };
                let location = if action == Frames {
                    let line = if let Page::Lines(line) = d.page {
                        Some(line)
                    } else {
                        None
                    };
                    frames::Location::first(doc, d.frame_at, line)
                } else {
                    d.frame_at
                        .and_then(|at| at.adjacent(doc, action == NextFrame))
                };
                let Some(at) = location else { return };
                if action == Frames {
                    d.frame_from = match d.page {
                        Page::Issues => frames::Origin::Issues(at),
                        Page::Lines(line) => frames::Origin::Line(line),
                        _ => frames::Origin::Browse,
                    };
                }
                d.frame_at = Some(at);
                d.frame = None;
                d.page = Page::Frame;
                d.scroll = gpui::ScrollHandle::new();
                Some(Request::Frame(at))
            }
            FrameLine => {
                let Some(reference) = d
                    .history
                    .document
                    .as_ref()
                    .and_then(|doc| d.frame_at?.current(doc))
                else {
                    return;
                };
                d.page = Page::Lines(reference.line);
                d.issues.clear();
                d.scroll = gpui::ScrollHandle::new();
                d.document = cx.focus_handle();
                d.show("", window, cx);
                return;
            }
            Zoom(scale) => {
                let Some(frames::Preview::Image(picture)) = &mut d.frame else {
                    return;
                };
                picture.scale = scale;
                d.scroll = gpui::ScrollHandle::new();
                d.show("", window, cx);
                return;
            }
            Links | PreviousLink | NextLink => {
                let Some(doc) = &d.history.document else {
                    return;
                };
                let n = doc.links.len();
                if n == 0 {
                    return;
                }
                let index = match d.page {
                    Page::Links(i) if action == NextLink => (i + 1) % n,
                    Page::Links(i) => (i + n - 1) % n,
                    _ => 0,
                };
                d.page = Page::Links(index);
                d.scroll = gpui::ScrollHandle::new();
                d.show("", window, cx);
                return;
            }
            Jump | Quote => {
                let (Page::Links(index), Some(selection)) = (d.page, selected) else {
                    return;
                };
                let Some(cut) = cut.filter(|(t, _)| Some(*t) == d.media && d.link_available(index))
                else {
                    d.show(
                        a.label(
                            "请先打开关联的本地影音。",
                            "Open the linked local media first.",
                        ),
                        window,
                        cx,
                    );
                    return;
                };
                let link = Citation {
                    index,
                    selection,
                    cut,
                };
                if action == Quote {
                    d.editing(Page::Edit(Edit::Quote(link)), "", window, cx);
                    return;
                }
                Some(Request::Seek(link))
            }
            Undo => {
                d.page = Page::Undo;
                d.scroll = gpui::ScrollHandle::new();
                d.show("", window, cx);
                return;
            }
            ConfirmUndo => d.history.undo.clone().map(Request::Undo),
            Lines | PreviousLine | NextLine => {
                let Some(doc) = &d.history.document else {
                    return;
                };
                let n = lines::count(doc.body());
                if n == 0 {
                    return;
                }
                let i = match d.page {
                    Page::Lines(i) if action == NextLine => (i + 1) % n,
                    Page::Lines(i) => (i + n - 1) % n,
                    _ => 0,
                };
                d.page = Page::Lines(i);
                d.scroll = gpui::ScrollHandle::new();
                d.show("", window, cx);
                return;
            }
            Change => {
                let (Page::Lines(i), Some(doc)) = (d.page, &d.history.document) else {
                    return;
                };
                let Some(initial) = lines::get(doc.body(), i).map(str::to_owned) else {
                    return;
                };
                let edit = Edit::Line(doc.selection, i);
                d.editing(Page::Edit(edit), &initial, window, cx);
                return;
            }
            Recover => selected.map(|to| Request::Write(Edit::Recover(to), String::new())),
            Find | Save | SaveCopy => {
                let draft = &d.field.read(cx).draft;
                if draft.error.is_some() || draft.mark.is_some() {
                    return;
                }
                let text = draft.text.clone();
                match d.page {
                    Page::Search if action == Find => Some(Request::List(text)),
                    Page::Edit(Edit::New(None)) if action == Save && d.excerpt.is_some() => {
                        if text.trim().is_empty() {
                            d.show(
                                a.label("请先输入批注。", "Enter an annotation first."),
                                window,
                                cx,
                            );
                            return;
                        }
                        d.excerpt
                            .clone()
                            .map(|excerpt| Request::Annotate(excerpt, text))
                    }
                    Page::Edit(edit) if action == SaveCopy && d.dirty(cx) => {
                        if !d.conflict {
                            return;
                        }
                        d.history
                            .document
                            .as_ref()
                            .and_then(|doc| doc.conflict_copy(edit, text))
                    }
                    Page::Edit(edit) if action == Save && d.dirty(cx) => {
                        Some(Request::Write(edit, text))
                    }
                    _ => {
                        d.show(a.label("内容未更改。", "No changes."), window, cx);
                        return;
                    }
                }
            }
            Export => {
                if let Some(to) = selected {
                    self.choose_note_export(to, window, cx);
                }
                return;
            }
            Confirm => {
                let Page::Confirm(to) = d.page else { return };
                if selected != Some(to) {
                    return;
                }
                d.destination.take().map(|path| Request::Export(to, path))
            }
        };
        if let Some(request) = request {
            self.submit_notes(request, window, cx);
        }
    }

    pub(in crate::ui::study) fn notes_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(d) = self.study.notes.as_ref() else {
            return;
        };
        let key = &event.keystroke;
        let mods = key.modifiers;
        if mods.alt
            || mods.control
            || mods.platform
            || !foreground(window)
            || (d.field() && d.field.read(cx).draft.mark.is_some())
        {
            return;
        }
        let activation = match key.key.as_str() {
            "escape" if !event.is_held => Some(d.escape()),
            "left" | "right" if d.preview() && d.document.is_focused(window) => {
                let next = key.key == "right";
                match d.page {
                    Page::Originals => Some(if next { Action::Next } else { Action::Previous }),
                    Page::Browse if d.history.rows.len() > 1 => {
                        Some(if next { Action::Next } else { Action::Previous })
                    }
                    Page::Lines(_) => Some(if next {
                        Action::NextLine
                    } else {
                        Action::PreviousLine
                    }),
                    Page::Links(_) => Some(if next {
                        Action::NextLink
                    } else {
                        Action::PreviousLink
                    }),
                    Page::Frame if matches!(&d.frame, Some(frames::Preview::Image(p)) if p.scale != frames::Scale::Fit) =>
                    {
                        let mut offset = d.scroll.offset();
                        offset.x += if next { -px(48.) } else { px(48.) };
                        d.scroll.set_offset(offset);
                        cx.notify();
                        None
                    }
                    Page::Frame => Some(if next {
                        Action::NextFrame
                    } else {
                        Action::PreviousFrame
                    }),
                    _ => return,
                }
            }
            "enter"
                if !event.is_held
                    && d.page == Page::Frame
                    && d.preview()
                    && d.document.is_focused(window) =>
            {
                Some(match &d.frame {
                    Some(frames::Preview::Image(p)) => Action::Zoom(p.scale.next()),
                    _ => Action::FrameLine,
                })
            }
            "enter"
                if !event.is_held
                    && matches!(d.page, Page::Lines(_) | Page::Links(_))
                    && d.preview()
                    && d.document.is_focused(window) =>
            {
                Some(if matches!(d.page, Page::Links(_)) {
                    Action::Jump
                } else {
                    Action::Change
                })
            }
            "enter" if d.field() && !event.is_held && d.field.read(cx).focus.is_focused(window) => {
                Some(if d.page == Page::Search {
                    Action::Find
                } else {
                    Action::Save
                })
            }
            "tab" | "f6" => {
                let mut order = Vec::new();
                if d.preview() {
                    order.push(d.document.clone());
                }
                if d.field() {
                    order.push(d.field.read(cx).focus.clone());
                }
                order.extend(d.controls.iter().map(|(_, f)| f.clone()));
                let n = order.len();
                if n == 0 {
                    return;
                }
                let next = order
                    .iter()
                    .position(|f| f.is_focused(window))
                    .map_or(0, |i| (i + if mods.shift { n - 1 } else { 1 }) % n);
                window.focus(&order[next], cx);
                None
            }
            name if d.preview() && d.document.is_focused(window) => {
                let mut offset = d.scroll.offset();
                match name {
                    "up" => offset.y += px(32.),
                    "down" => offset.y -= px(32.),
                    "pageup" => offset.y += px(124.),
                    "pagedown" => offset.y -= px(124.),
                    "home" => offset.y = px(0.),
                    "end" => offset.y = -d.scroll.max_offset().y,
                    _ => return,
                }
                d.scroll.set_offset(offset);
                cx.notify();
                None
            }
            _ => return,
        };
        if let Some(action) = activation
            && let Some((_, origin)) = d.controls.iter().find(|(a, _)| *a == action)
        {
            self.notes_action(&origin.clone(), window, cx);
        }
        window.prevent_default();
        cx.stop_propagation();
    }
}
