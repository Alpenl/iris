//! Native, profile-owned notes remain available with every extension disabled.
//! Only the current preview is rendered. No document is sent to a plugin.
mod actions;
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
use gpui::{AppContext, ScrollHandle};
use source::{Edit, History, Key, Reply, Request, Selection};
use std::path::{Path, PathBuf};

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
    Search,
    Find,
    New,
    Media,
    Append,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Browse,
    Interrupted,
    Search,
    Lines(usize),
    Edit(Edit),
    Picking(Selection),
    Confirm(Selection),
}

pub(super) struct Notes {
    owner: (u64, u64),
    appearance: Appearance,
    prior: WeakFocusHandle,
    dialog: FocusHandle,
    _window: [Subscription; 2],
    history: History,
    excerpt: Option<String>,
    page: Page,
    field: Entity<SingleLine>,
    document: FocusHandle,
    scroll: ScrollHandle,
    controls: Vec<(Action, FocusHandle)>,
    status: String,
    discard: bool,
    conflict: bool,
    pending: Option<CancelToken>,
    destination: Option<Destination>,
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
        (self.history.document.is_some() || self.page == Page::Interrupted)
            && self.pending.is_none()
            && !self.discard
            && !matches!(self.page, Page::Search | Page::Edit(Edit::New(_)))
    }

    fn selection(&self) -> Option<Selection> {
        Some(self.history.document.as_ref()?.selection)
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
            Page::Interrupted => vec![Back, Copy],
            Page::Search => vec![Back, Find],
            Page::Edit(_) if self.conflict => vec![Back, SaveCopy, Copy, Save],
            Page::Edit(_) => vec![Back, Save, Copy],
            Page::Lines(_) => vec![Back, PreviousLine, NextLine, Change],
            Page::Confirm(_) => vec![Back, Confirm],
            Page::Picking(_) => vec![Back],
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
                    if !doc.body().is_empty() {
                        actions.push(Lines);
                    }
                    actions.push(if matches!(doc.selection.key, Key::Saved(_)) {
                        Export
                    } else {
                        Recover
                    });
                }
                actions
            }
        }
    }

    fn mount(&mut self, window: &mut Window, cx: &mut Context<Desktop>) {
        self.controls = self
            .actions()
            .into_iter()
            .map(|a| (a, cx.focus_handle()))
            .collect();
        let focus = if self.field() {
            self.field.read(cx).focus.clone()
        } else if self.preview()
            && matches!(self.page, Page::Browse | Page::Interrupted | Page::Lines(_))
        {
            self.document.clone()
        } else {
            self.controls[0].1.clone()
        };
        window.focus(&focus, cx);
        cx.notify();
    }

    fn show(&mut self, status: impl Into<String>, window: &mut Window, cx: &mut Context<Desktop>) {
        self.status = status.into();
        self.mount(window, cx);
    }

    fn stop(&mut self) {
        if let Some(token) = self.pending.take() {
            token.cancel();
        }
        if matches!(self.page, Page::Picking(_) | Page::Confirm(_)) {
            self.page = Page::Browse;
        }
        self.destination = None;
    }

    pub(super) fn pause(&mut self, window: &mut Window, cx: &mut Context<Desktop>) {
        // Native save panels can suspend the owner. They can only return a
        // proposal. Publishing always requires another foreground action.
        if matches!(self.page, Page::Picking(_)) {
            return;
        }
        if self.pending.is_some() || self.destination.is_some() {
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
        if matches!(self.page, Page::Edit(Edit::New(Some(_)))) {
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
            Ok(Reply::Selected(at, doc)) => {
                self.history.at = at;
                self.history.document = Some(doc);
                ""
            }
            Ok(Reply::Saved(doc)) => {
                let copy = doc.copy;
                let annotated = self.excerpt.take().is_some();
                self.history = History {
                    rows: vec![doc.selection.key],
                    document: Some(doc),
                    ..History::default()
                };
                if annotated {
                    a.label(
                        "批注已保存。选择导出 ZIP 可取得原文摘录和批注。",
                        "Annotation saved. Choose Export ZIP for the excerpt and your annotation.",
                    )
                } else if copy {
                    a.label(
                        "已保存为冲突副本，保留原作。",
                        "Saved a conflict copy. The original is safe.",
                    )
                } else {
                    a.label(
                        "已保存。选择历史可查看全部笔记。",
                        "Saved. Open History to see all notes.",
                    )
                }
            }
            Ok(Reply::Exported(0)) => a.label(
                "已导出原文、便携版和附件。",
                "Exported original, portable Markdown and attachments.",
            ),
            Ok(Reply::Exported(n)) => {
                self.page = Page::Browse;
                let message = if a.english() {
                    format!("Exported with {n} missing or damaged attachments. See note.json.")
                } else {
                    format!("已导出，{n} 个附件缺失或损坏。请在 note.json 中核对引用。")
                };
                self.show(message, window, cx);
                return;
            }
            Err(e) => {
                let exporting = matches!(self.page, Page::Confirm(_));
                if exporting {
                    self.page = Page::Browse;
                }
                let error = match e {
                    DbError::Stale | DbError::Conflict if exporting => a.label("笔记已改变或目标已存在。请刷新历史并另选新文件。","The note changed or the destination exists. Refresh History and choose a new file."),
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
                return;
            }
        };
        self.page = Page::Browse;
        self.document = cx.focus_handle();
        self.scroll = ScrollHandle::new();
        self.show(status, window, cx);
    }
}

impl Desktop {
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
        self.submit_notes(Request::List(String::new()), window, cx);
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
            discard: false,
            conflict: false,
            pending: None,
            destination: None,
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
        let Some(d) = self.study.notes.as_mut() else {
            return;
        };
        if owner != d.owner || d.pending.is_some() || !foreground(window) {
            return;
        }
        if let Request::Write(Edit::New(Some(target)), _) = &request
            && media != Some(*target)
        {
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
        let Ok(job) = profile.submit(move |db| source::run(db, owner, &worker, request)) else {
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
            let reply = job.recv().await.unwrap_or(Err(DbError::Storage));
            let _ = weak.update_in(cx, |view, window, cx| {
                let Some(dialog) = view.notes_pending(&token) else {
                    return;
                };
                if !foreground(window) {
                    dialog.pause(window, cx);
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
        let Some(d) = self.study.notes.as_mut() else {
            return;
        };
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
                Ok(Ok(Some(path))) if !token.is_cancelled() => cx
                    .background_executor()
                    .spawn(async move { destination(path) })
                    .await.map(Some),
                Ok(Ok(None)) => Ok(None),
                _ => Err(()),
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
                    Err(()) => a.label("请选择尚不存在的本地 .zip 文件。","Choose a new local .zip file."),
                };
                d.show(status,window,cx);
            });
        }).detach();
    }
}

struct Destination {
    path: PathBuf,
    anchor: iris_base::fs_util::new_file::NewFile,
}

fn destination(path: PathBuf) -> Result<Destination, ()> {
    let parent = path.parent().ok_or(())?;
    let name = path.file_name().ok_or(())?;
    if !path.is_absolute()
        || path.as_os_str() != parent.join(name).as_os_str()
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
        || path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(());
    }
    let path = crate::startup::resolve_local(parent).ok_or(())?.join(name);
    if path.to_str().is_none_or(|s| {
        iris_base::text::has_control_or_bidi(s) || s.contains(['\u{2028}', '\u{2029}'])
    }) {
        return Err(());
    }
    let anchor = iris_base::fs_util::new_file::NewFile::selected(&path).map_err(|_| ())?;
    Ok(Destination { path, anchor })
}
