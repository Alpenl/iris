//! Native, profile-owned notes remain available with every extension disabled.
//! Only the current preview is rendered. No document is sent to a plugin.
mod actions;
mod export;
mod frames;
mod lines;
mod render;
mod source;
#[cfg(test)]
mod tests;

use super::{
    CancelToken, Context, DbError, Desktop, Entity, FocusHandle, Purpose, SingleLine, Subscription,
    WeakFocusHandle, Window, foreground,
};
use crate::ui::kit::Appearance;
use export::{Destination, destination};
use gpui::{AppContext, ScrollHandle};
pub(super) use source::Citation;
use source::{Edit, History, Key, Reply, Request, Selection};
use std::{path::Path, time::Duration};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Close,
    Copy,
    Stop,
    Back,
    Keep,
    Discard,
    Previous,
    Next,
    History,
    Originals,
    RestoreOriginal,
    Search,
    Find,
    New,
    Media,
    Append,
    Links,
    PreviousLink,
    NextLink,
    Frames,
    PreviousFrame,
    NextFrame,
    FrameLine,
    Zoom(frames::Scale),
    Jump,
    Quote,
    Undo,
    ConfirmUndo,
    Lines,
    PreviousLine,
    NextLine,
    Change,
    Save,
    SaveCopy,
    Recover,
    Export,
    Confirm,
}

/// Where an action sits in the dialog, in reading order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    Back,
    Turn,
    Tool,
    Aside,
    Answer,
    Main,
    Header,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Browse,
    Originals,
    Interrupted,
    Search,
    Lines(usize),
    Links(usize),
    Frame,
    Undo,
    Edit(Edit),
    Picking(Selection),
    Confirm(Selection),
    Issues,
}

pub(super) struct Notes {
    owner: (u64, u64),
    appearance: Appearance,
    prior: WeakFocusHandle,
    dialog: FocusHandle,
    _window: [Subscription; 2],
    history: History,
    originals: Option<source::Originals>,
    frame_at: Option<frames::Location>,
    frame_from: frames::Origin,
    frame: Option<frames::Preview>,
    excerpt: Option<String>,
    page: Page,
    field: Entity<SingleLine>,
    document: FocusHandle,
    scroll: ScrollHandle,
    controls: Vec<(Action, FocusHandle)>,
    status: String,
    failed: bool,
    discard: bool,
    conflict: bool,
    pending: Option<CancelToken>,
    destination: Option<Destination>,
    issues: String,
    media: Option<super::Target>,
}

impl Drop for Notes {
    fn drop(&mut self) {
        if let Some(stop) = self.pending.take() {
            stop.cancel();
        }
    }
}

impl Notes {
    fn field(&self) -> bool {
        !self.discard && self.pending.is_none() && matches!(self.page, Page::Search | Page::Edit(_))
    }

    fn preview(&self) -> bool {
        if self.excerpt.is_some() {
            return self.field() && matches!(self.page, Page::Edit(Edit::New(None)));
        }
        (self.history.document.is_some()
            || matches!(self.page, Page::Interrupted | Page::Originals))
            && self.pending.is_none()
            && !self.discard
            && !matches!(self.page, Page::Search | Page::Edit(Edit::New(_)))
    }

    fn selection(&self) -> Option<Selection> {
        Some(self.history.document.as_ref()?.selection)
    }

    fn link_available(&self, index: usize) -> bool {
        let Some(doc) = self.history.document.as_ref() else {
            return false;
        };
        let Some((_, link)) = doc.links.get(index) else {
            return false;
        };
        self.media.is_some_and(|t| match &doc.target {
            super::NoteTarget::Media(key) => *key == t.media,
            super::NoteTarget::General => link.media.is_some(),
            super::NoteTarget::Unmatched(_) => false,
        })
    }

    fn actions(&self) -> Vec<Action> {
        use Action::*;
        if self.pending.is_some() {
            return vec![Stop];
        }
        if self.discard {
            return vec![Keep, Discard];
        }
        match self.page {
            Page::Originals => {
                let mut actions = vec![Back];
                if let Some(view) = &self.originals {
                    if view.count > 1 {
                        actions.extend([Previous, Next]);
                    }
                    if view
                        .selected
                        .as_ref()
                        .is_some_and(|entry| entry.available())
                    {
                        actions.push(RestoreOriginal);
                    }
                }
                actions
            }
            Page::Interrupted => vec![Back, Copy],
            Page::Search => vec![Back, Find],
            Page::Edit(_) if self.conflict => vec![Back, SaveCopy, Copy, Save],
            Page::Edit(_) => vec![Back, Save, Copy],
            Page::Lines(line) => {
                let mut actions = vec![Back, PreviousLine, NextLine, Change];
                if self.history.document.as_ref().is_some_and(|doc| {
                    frames::Location::first(doc, self.frame_at, Some(line)).is_some()
                }) {
                    actions.push(Frames);
                }
                actions
            }
            Page::Frame => {
                let mut actions = vec![Back, FrameLine];
                if self
                    .history
                    .document
                    .as_ref()
                    .is_some_and(|doc| doc.frames.len() > 1)
                {
                    actions.extend([PreviousFrame, NextFrame]);
                }
                if let Some(frames::Preview::Image(image)) = &self.frame {
                    use frames::Scale::*;
                    actions.extend(
                        [Fit, Actual, Double]
                            .into_iter()
                            .filter(|s| *s != image.scale)
                            .map(Zoom),
                    );
                }
                actions
            }
            Page::Links(index) => {
                let mut actions = vec![Back];
                if self
                    .history
                    .document
                    .as_ref()
                    .is_some_and(|d| d.links.len() > 1)
                {
                    actions.extend([PreviousLink, NextLink]);
                }
                if self.link_available(index) {
                    actions.push(Jump);
                    if self
                        .selection()
                        .is_some_and(|s| matches!(s.key, Key::Saved(_)))
                    {
                        actions.push(Quote);
                    }
                }
                actions
            }
            Page::Undo => vec![Back, ConfirmUndo],
            Page::Confirm(_) => vec![Back, Confirm],
            Page::Issues if self.frame_at.is_some() => vec![Back, Frames],
            Page::Picking(_) | Page::Issues => vec![Back],
            Page::Browse => {
                let mut actions = vec![Close, History, Search, New];
                if self.media.is_some() {
                    actions.push(Media);
                }
                if self.history.rows.len() > 1 {
                    actions.extend([Previous, Next]);
                }
                if let Some(doc) = &self.history.document {
                    actions.push(Append);
                    if !doc.links.is_empty() {
                        actions.push(Links);
                    }
                    if !doc.frames.is_empty() {
                        actions.push(Frames);
                    }
                    if self
                        .history
                        .undo
                        .as_ref()
                        .and_then(|u| u.added(doc))
                        .is_some()
                    {
                        actions.push(Undo);
                    }
                    if !doc.body().is_empty() {
                        actions.push(Lines);
                    }
                    actions.push(if matches!(doc.selection.key, Key::Saved(_)) {
                        Export
                    } else {
                        Recover
                    });
                }
                actions.push(Originals);
                actions
            }
        }
    }

    fn place(&self, action: Action) -> Place {
        use Action::*;
        match action {
            Back => Place::Back,
            Previous | Next | PreviousLink | NextLink | PreviousFrame | NextFrame
            | PreviousLine | NextLine => Place::Turn,
            Append | Links | Frames | Undo | Lines | Export | FrameLine | Zoom(_) => Place::Tool,
            Copy if self.page != Page::Interrupted => Place::Aside,
            History | Originals => Place::Aside,
            Stop | Keep | New | Media | Quote => Place::Answer,
            Save if self.conflict => Place::Answer,
            Copy | Save | SaveCopy | Discard | Find | Change | Jump | Recover | RestoreOriginal
            | ConfirmUndo | Confirm => Place::Main,
            Search | Close => Place::Header,
        }
    }

    fn mount(&mut self, window: &mut Window, cx: &mut Context<Desktop>) {
        if self.page != Page::Frame {
            self.frame = None;
        }
        let mut actions = self.actions();
        actions.sort_by_key(|a| (self.place(*a), *a == Action::Close));
        self.controls = actions
            .into_iter()
            .map(|a| (a, cx.focus_handle()))
            .collect();
        let focus = if self.field() {
            self.field.read(cx).focus.clone()
        } else if self.preview()
            && matches!(
                self.page,
                Page::Browse
                    | Page::Originals
                    | Page::Interrupted
                    | Page::Issues
                    | Page::Lines(_)
                    | Page::Links(_)
                    | Page::Frame
            )
        {
            self.document.clone()
        } else {
            self.controls
                .iter()
                .find(|(a, _)| self.place(*a) != Place::Aside)
                .unwrap_or(&self.controls[0])
                .1
                .clone()
        };
        window.focus(&focus, cx);
        cx.notify();
    }

    fn show(&mut self, status: impl Into<String>, window: &mut Window, cx: &mut Context<Desktop>) {
        self.status = status.into();
        self.failed = false;
        self.mount(window, cx);
    }

    fn leave_frame(&mut self) {
        if self.page != Page::Frame {
            return;
        }
        self.frame = None;
        self.scroll = ScrollHandle::new();
        self.page = match self.frame_from {
            frames::Origin::Browse => Page::Browse,
            frames::Origin::Line(line) => Page::Lines(line),
            frames::Origin::Issues(first) => {
                self.frame_at = Some(first);
                Page::Issues
            }
        };
    }

    fn leave_originals(&mut self) {
        if self.page == Page::Originals {
            self.originals = None;
            self.scroll = ScrollHandle::new();
            self.page = Page::Browse;
        }
    }

    fn stop(&mut self) {
        if let Some(token) = self.pending.take() {
            token.cancel();
        }
        self.leave_frame();
        self.leave_originals();
        if matches!(self.page, Page::Picking(_) | Page::Confirm(_) | Page::Undo) {
            self.page = Page::Browse;
        }
        self.destination = None;
        self.failed = false;
    }

    pub(super) fn pause(&mut self, window: &mut Window, cx: &mut Context<Desktop>) {
        // Native save panels can suspend the owner. They can only return a
        // proposal. Publishing always requires another foreground action.
        if matches!(self.page, Page::Picking(_)) {
            return;
        }
        if self.pending.is_some()
            || self.destination.is_some()
            || matches!(self.page, Page::Undo | Page::Frame | Page::Originals)
        {
            self.stop();
            self.status = self
                .appearance
                .label(
                    "窗口已切换。请先核对操作结果，再重新选择。",
                    "Window changed. Check the result before trying again.",
                )
                .into();
        }
        self.mount(window, cx);
    }

    pub(super) fn refresh_media(
        &mut self,
        current: Option<super::Target>,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        if self.media == current {
            return;
        }
        self.media = current;
        if matches!(self.page, Page::Links(_)) {
            self.stop();
            self.page = Page::Browse;
            self.status = self
                .appearance
                .label(
                    "媒体已更换，请重新选择时间链接。",
                    "Media changed. Select a time link again.",
                )
                .into();
        } else if matches!(self.page, Page::Edit(Edit::New(Some(_)) | Edit::Quote(_))) {
            self.stop();
            self.status = self
                .appearance
                .label(
                    "当前媒体已更换。已保留输入，请先核对旧笔记。",
                    "Media changed. Your input is still here. Check the original note first.",
                )
                .into();
        }
        self.mount(window, cx);
    }

    fn editing(
        &mut self,
        page: Page,
        initial: &str,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        let a = self.appearance;
        let purpose = if page == Page::Search {
            Purpose::NoteSearch {
                english: a.english(),
            }
        } else {
            Purpose::NoteEdit {
                english: a.english(),
            }
        };
        let field = cx.new(|cx| {
            let mut field = SingleLine::new(purpose, cx);
            field.draft.edit(None, initial, false, None);
            field
        });
        if field.read(cx).draft.error.is_some() {
            self.show(
                a.label(
                    "此行无法在单行输入框中完整编辑。原文已保留。",
                    "This line cannot be edited in full. The original is unchanged.",
                ),
                window,
                cx,
            );
            return;
        }
        self.field = field;
        self.excerpt = None;
        self.page = page;
        self.conflict = false;
        self.show("", window, cx);
    }

    fn finish(
        &mut self,
        reply: Result<Reply, DbError>,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        let a = self.appearance;
        self.pending = None;
        self.conflict = matches!(
            (&reply, self.page),
            (Err(DbError::Conflict), Page::Edit(Edit::Line(to, _) | Edit::Append(to)))
                if matches!(to.key, Key::Saved(_)) && Some(to) == self.selection()
        );
        let mut next_page = Page::Browse;
        let status = match reply {
            Ok(Reply::Loaded(history)) => {
                self.history = history;
                if self.history.document.is_none() {
                    a.label("没有找到笔记。", "No notes found.")
                } else if self.page == Page::Search {
                    a.label("已列出匹配的已保存笔记。", "Showing matching saved notes.")
                } else {
                    a.label(
                        "已保存笔记按最新修订排列，草稿在最后。",
                        "Newest saved notes first, followed by drafts.",
                    )
                }
            }
            Ok(Reply::Originals(view)) => {
                self.leave_originals();
                if view.count == 0 {
                    a.label("没有可找回的原文。", "No detached originals found.")
                } else {
                    let status = match view.selected.as_ref() {
                        None => a.label("此原文无法读取，已保留原件。", "Cannot read this original. The file is unchanged."),
                        Some(entry) if !entry.available() => a.label("已有找回记录，请核对历史与草稿。", "Recovery already recorded. Check History and drafts."),
                        Some(_) => a.label("请核对原文。确认后仅将文字另存为通用草稿，原件保留。", "Review the original. Confirm to copy only the text into a new general draft. The original stays intact."),
                    };
                    self.originals = Some(view);
                    next_page = Page::Originals;
                    status
                }
            }
            Ok(Reply::Restored(doc)) => {
                self.leave_originals();
                self.history.undo = None;
                self.history.at = self.history.rows.len();
                self.history.rows.push(doc.selection.key);
                self.history.document = Some(doc);
                a.label(
                    "已找回到新草稿，原件保留。",
                    "Recovered to a new draft. The original is unchanged.",
                )
            }
            Ok(Reply::Selected(at, doc)) => {
                self.history.undo = None;
                self.history.at = at;
                self.history.document = Some(doc);
                ""
            }
            Ok(Reply::Returned(history, index)) => {
                self.history = history;
                if let Some(index) = index {
                    next_page = Page::Links(index);
                    a.label(
                        "已回到上次查看的时间链接。",
                        "Returned to the last time link.",
                    )
                } else {
                    a.label(
                        "原笔记已更改，已重新打开历史。",
                        "The note changed. History was refreshed.",
                    )
                }
            }
            Ok(Reply::Seek(..)) => a.label(
                "播放目标已更换，未跳转。",
                "The playback target changed. No seek was sent.",
            ),
            Ok(Reply::Frame(at, decoded)) => {
                if self.page == Page::Frame
                    && self.frame_at == Some(at)
                    && self
                        .history
                        .document
                        .as_ref()
                        .is_some_and(|doc| at.current(doc).is_some())
                {
                    self.frame = Some(decoded.mount(window, cx));
                    next_page = Page::Frame;
                    ""
                } else {
                    a.label(
                        "笔记已更换，请重新选择帧图。",
                        "The note changed. Select the frame again.",
                    )
                }
            }
            Ok(Reply::Saved(doc)) => {
                let new_copy = doc.copy
                    && self
                        .selection()
                        .is_none_or(|old| old.key != doc.selection.key);
                let annotated = self.excerpt.take().is_some();
                let edit = if let Page::Edit(edit) = self.page {
                    next_page = match edit {
                        Edit::Line(_, i) => lines::count(doc.body())
                            .checked_sub(1)
                            .map_or(Page::Browse, |last| Page::Lines(i.min(last))),
                        Edit::Quote(link) if link.index < doc.links.len() => {
                            Page::Links(link.index)
                        }
                        _ => Page::Browse,
                    };
                    Some(edit)
                } else {
                    None
                };
                self.history.remember(doc, edit);
                if self.page == Page::Undo {
                    a.label(
                        "已撤销这次追加，保留此前内容。",
                        "Append undone. Earlier text was kept.",
                    )
                } else if annotated {
                    a.label(
                        "批注已保存。选择导出 ZIP 可取得原文摘录和批注。",
                        "Annotation saved. Choose Export ZIP for the excerpt and your annotation.",
                    )
                } else if new_copy {
                    a.label(
                        "已保存为冲突副本，保留原作。",
                        "Saved a conflict copy. The original is safe.",
                    )
                } else if matches!(edit, Some(Edit::Quote(_))) {
                    a.label(
                        "已在笔记末尾追加带时间链接的批注。",
                        "Appended your annotation with a time link.",
                    )
                } else {
                    a.label(
                        "已保存。选择历史可查看全部笔记。",
                        "Saved. Open History to see all notes.",
                    )
                }
            }
            Ok(Reply::Exported(issues)) if issues.is_empty() => a.label(
                "已导出原文、便携版和附件。",
                "Exported original, portable Markdown and attachments.",
            ),
            Ok(Reply::Exported(issues)) => {
                let (message, mut list) = export::report(&issues, a.english());
                self.frame_at = self.history.document.as_ref().and_then(|doc| {
                    let (first, rows) = frames::omitted(doc, &issues, a.english())?;
                    list.push_str("\n\n");
                    list.push_str(&rows);
                    Some(first)
                });
                self.issues = list;
                self.page = Page::Issues;
                self.document = cx.focus_handle();
                self.scroll = ScrollHandle::new();
                self.show(message, window, cx);
                self.failed = true;
                return;
            }
            Err(e) => {
                self.leave_frame();
                let recovering = self.page == Page::Originals;
                self.leave_originals();
                let exporting = matches!(self.page, Page::Confirm(_));
                if exporting {
                    self.page = Page::Browse;
                } else if self.page == Page::Undo {
                    self.history.undo = None;
                    self.page = Page::Browse;
                }
                let error = match e {
                    DbError::Stale | DbError::Conflict | DbError::Invalid if recovering => a.label(
                        "原文已改变或已有找回记录，请核对历史后重新选择。",
                        "The original changed or was already recovered. Check History and select again.",
                    ),
                    DbError::Stale | DbError::Conflict | DbError::Invalid if exporting => export::failure(a, e),
                    DbError::Stale if matches!(self.page, Page::Links(_) | Page::Edit(Edit::Quote(_))) => a.label(
                        "时间超出范围，或媒体与链接不匹配。请核对原件。",
                        "Time out of range or media mismatch. Check the original file.",
                    ),
                    DbError::Conflict if self.conflict => a.label(
                        "作品已有更新或草稿。可将打开时的修订和本次编辑另存为副本，原作和已有草稿都会保留。",
                        "The note changed or has a draft. Save the version you opened with your edits as a copy to keep the original and existing drafts.",
                    ),
                    DbError::Conflict | DbError::Stale => a.label("所选修订已改变或仍有草稿。请先查看历史并核对。","The revision changed or a draft exists. Check History first."),
                    DbError::Limit => a.label("正文或附件超出限制，原件已保留。","Text or attachments exceed the limit. The original is safe."),
                    DbError::Invalid => a.label("输入或导出位置无效，未覆盖原件。","Invalid input or destination. The original is safe."),
                    _ => a.label("结果未确认，请先核对历史或目标文件。","Result unconfirmed. Check History or the destination before retrying."),
                };
                self.show(error, window, cx);
                self.failed = true;
                return;
            }
        };
        self.page = next_page;
        self.document = cx.focus_handle();
        self.scroll = ScrollHandle::new();
        self.show(status, window, cx);
    }
}

impl Desktop {
    fn note_cut(&self) -> Option<(super::Target, Duration)> {
        let target = self.current_progress()?;
        let duration = self.player.state().duration?;
        (!self.choosing
            && !self.reference_mode().preview()
            && self.source_playback.is_none()
            && matches!(
                self.shortcut_content(),
                iris_app::shortcuts::Content::Video | iris_app::shortcuts::Content::Audio
            )
            && self.command_owner() == Some(target.load)
            && !duration.is_zero())
        .then_some((target, duration))
    }

    fn notes_owner(&self) -> Option<(u64, u64)> {
        if self.mode != crate::startup::Mode::Normal
            || self.player.phase() == iris_app::Phase::Closed
        {
            return None;
        }
        let client = self.profile.as_ref()?;
        Some((client.profile_id(), client.session_id()))
    }

    pub(in crate::ui) fn begin_notes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open() || self.choosing || !foreground(window) {
            return;
        }
        let Some(owner) = self.notes_owner() else {
            return;
        };
        self.mount_notes(owner, window, cx);
        let request = match self.study.note_return.take() {
            Some(link) if self.note_cut() == Some(link.cut) => Request::Return(link),
            _ => Request::List(String::new()),
        };
        self.submit_notes(request, window, cx);
    }

    /// The viewer has explicitly handed the selected passage to this
    /// window. Do not start a profile job until the user adds text and saves.
    pub(in crate::ui) fn begin_viewer_annotation(
        &mut self,
        owner: (u64, u64),
        excerpt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.notes_owner() != Some(owner)
            || self.modal_open()
            || self.choosing
            || !foreground(window)
            || !source::valid_excerpt(&excerpt)
        {
            self.message = Some(self.appearance.label(
                "无法为当前段落添加批注。未保存摘录。",
                "This passage cannot be annotated. No excerpt was saved.",
            ));
            cx.notify();
            return;
        }
        self.mount_notes(owner, window, cx);
        if let Some(notes) = &mut self.study.notes {
            notes.editing(Page::Edit(Edit::New(None)), "", window, cx);
            notes.excerpt = Some(excerpt);
            notes.show(self.appearance.label(
                "请核对摘录并输入批注。选择保存后，两者才会写入本机笔记。",
                "Review the excerpt and enter an annotation. Choose Save note to store both locally.",
            ), window, cx);
        }
    }

    /// On revocation keep only the local text. Never use the former selection,
    /// plugin, staged payload or receipt to infer a new note destination.
    pub(super) fn retain_note_input(
        &mut self,
        target: super::Target,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = (target.media.profile.0, target.session);
        if self.notes_owner() != Some(owner) || self.modal_open() || self.choosing {
            return;
        }
        self.mount_notes(owner, window, cx);
        if let Some(notes) = self.study.notes.as_mut() {
            notes.field.update(cx, |field, _| field.draft.text = text);
            notes.page = Page::Interrupted;
            notes.show(self.appearance.label(
                "授权或媒体已改变。只保留本窗口的输入，未自动重发。请先核对历史。",
                "Access or media changed. This window kept your input without retrying. Check History first.",
            ),window,cx);
        }
    }

    fn mount_notes(&mut self, owner: (u64, u64), window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_preview(cx);
        self.cancel_speed(cx);
        self.shortcut_keys.clear();
        self.study.notes = Some(Notes {
            owner,
            appearance: self.appearance,
            prior: window
                .focused(cx)
                .unwrap_or_else(|| self.focus.clone())
                .downgrade(),
            dialog: cx.focus_handle(),
            _window: Self::watch_study_window(window, cx),
            history: History::default(),
            originals: None,
            frame_at: None,
            frame_from: frames::Origin::Browse,
            frame: None,
            excerpt: None,
            page: Page::Browse,
            field: cx.new(|cx| {
                SingleLine::new(
                    Purpose::NoteEdit {
                        english: self.appearance.english(),
                    },
                    cx,
                )
            }),
            document: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            controls: Vec::new(),
            status: String::new(),
            failed: false,
            discard: false,
            conflict: false,
            pending: None,
            destination: None,
            issues: String::new(),
            media: self.current_progress(),
        });
    }

    fn notes_pending(&mut self, token: &CancelToken) -> Option<&mut Notes> {
        let owner = self.notes_owner()?;
        self.study.notes.as_mut().filter(|d| {
            d.owner == owner
                && !token.is_cancelled()
                && d.pending.as_ref().is_some_and(|p| p.same_token(token))
        })
    }

    fn submit_notes(&mut self, request: Request, window: &mut Window, cx: &mut Context<Self>) {
        let Some(owner) = self.notes_owner() else {
            return;
        };
        let media = self.current_progress();
        let cut = self.note_cut();
        let Some(d) = self.study.notes.as_mut() else {
            return;
        };
        if owner != d.owner || d.pending.is_some() || !foreground(window) {
            return;
        }
        let changed = match &request {
            Request::Write(Edit::New(Some(target)), _) => media != Some(*target),
            Request::Frame(at) => {
                d.frame_at != Some(*at)
                    || d.history
                        .document
                        .as_ref()
                        .is_none_or(|doc| at.current(doc).is_none())
            }
            Request::Write(Edit::Quote(link), _) | Request::Seek(link) => {
                cut != Some(link.cut) || d.selection() != Some(link.selection)
            }
            _ => false,
        };
        if changed {
            if d.page == Page::Frame {
                d.leave_frame();
                d.show(
                    self.appearance.label(
                        "笔记已更换，请重新选择帧图。",
                        "The note changed. Select the frame again.",
                    ),
                    window,
                    cx,
                );
                return;
            }
            d.show(
                self.appearance.label(
                    "当前媒体已改变，请重新选择。",
                    "Media changed. Select again.",
                ),
                window,
                cx,
            );
            return;
        }
        let Some(profile) = self.profile.as_ref() else {
            return;
        };
        let token = CancelToken::new();
        let worker = token.clone();
        let returning = matches!(request, Request::Return(_));
        let Ok(job) = profile.submit(move |db| source::run(db, owner, &worker, request)) else {
            d.leave_frame();
            if matches!(d.page, Page::Confirm(_)) {
                d.page = Page::Browse;
            }
            d.show(
                self.appearance
                    .label(super::BUSY, "Profile busy. Try again later."),
                window,
                cx,
            );
            return;
        };
        d.pending = Some(token.clone());
        d.show(
            self.appearance
                .label("正在处理本机笔记…", "Working on local notes…"),
            window,
            cx,
        );
        cx.spawn_in(window, async move |weak, cx| {
            let mut reply = job.recv().await.unwrap_or(Err(DbError::Storage));
            let _ = weak.update_in(cx, |view, window, cx| {
                let now = view.note_cut();
                let Some(dialog) = view.notes_pending(&token) else {
                    return;
                };
                if !foreground(window) {
                    dialog.pause(window, cx);
                    return;
                }
                if returning && cut != now {
                    reply = Err(DbError::Stale);
                }
                if let Ok(Reply::Seek(link, position)) = &reply
                    && let Page::Links(index) = dialog.page
                    && dialog
                        .selection()
                        .is_some_and(|s| link.current(now, s, index))
                    && *position <= link.cut.1
                {
                    let prior = dialog.prior.upgrade();
                    view.study.notes = None;
                    window.focus(&prior.unwrap_or_else(|| view.focus.clone()), cx);
                    view.study.note_return = Some(*link);
                    view.perform(iris_app::Action::Seek(*position), cx);
                    cx.notify();
                    return;
                }
                dialog.finish(reply, window, cx);
            });
        })
        .detach();
    }

    fn choose_note_export(
        &mut self,
        selected: Selection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(profile) = self.profile.clone() else {
            return;
        };
        let Some(d) = self.study.notes.as_mut() else {
            return;
        };
        let owner = d.owner;
        let token = CancelToken::new();
        d.page = Page::Picking(selected);
        d.pending = Some(token.clone());
        d.show(
            d.appearance
                .label("请选择新的 ZIP 文件。", "Choose a new ZIP file."),
            window,
            cx,
        );
        let picked = cx.prompt_for_new_path(Path::new(""), Some("Iris-note.zip"));
        cx.spawn_in(window, async move |weak,cx| {
            let output = match picked.await {
                Ok(Ok(Some(path))) if !token.is_cancelled() => {
                    let target = cx.background_executor().spawn(async move { destination(path) }).await;
                    export::review(profile, owner, token.clone(), selected, target).await.map(Some)
                }
                Ok(Ok(None)) => Ok(None),
                _ => Err(DbError::Invalid),
            };
            let _ = weak.update_in(cx, |view,window,cx| {
                let Some(d) = view.notes_pending(&token) else { return };
                if d.page != Page::Picking(selected) || d.selection() != Some(selected) { return; }
                d.pending = None;
                d.page = Page::Browse;
                let a = d.appearance;
                let status = match output {
                    Ok(Some(path)) => {
                        d.destination = Some(path);
                        d.page = Page::Confirm(selected);
                        a.label(
                            "请核对笔记修订和目标。ZIP 包含完整原文、便携版及可用附件。",
                            "Review the revision and destination. ZIP includes the original, portable Markdown and available attachments.",
                        )
                    }
                    Ok(None) => a.label("已取消导出。","Export cancelled."),
                    Err(error) => export::failure(a, error),
                };
                d.show(status,window,cx);
            });
        }).detach();
    }
}
