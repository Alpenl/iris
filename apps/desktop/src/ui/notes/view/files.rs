//! Exporting, going back to the saved text, and finding lost originals.
use super::super::{preview, store};
use super::{NotesView, ask, popup::Popup, progress::Job, text};
use gpui::Context;
use iris_data::{annotations::FrameIssue, db::DbError};
use std::{path::Path, time::Duration};

pub(super) fn omitted(issues: &[FrameIssue], english: bool) -> Option<String> {
    let missing = issues
        .iter()
        .filter(|issue| matches!(issue, FrameIssue::Missing(_)))
        .count();
    let damaged = issues.len() - missing;
    if issues.is_empty() {
        return None;
    }
    // The start of each name is enough to find the line in the note.
    let names = issues
        .iter()
        .map(|issue| match issue {
            FrameIssue::Missing(digest) | FrameIssue::Damaged(digest) => {
                digest.get(..8).unwrap_or(digest)
            }
        })
        .collect::<Vec<_>>();
    Some(if english {
        format!(
            "Exported without some pictures: {missing} missing, {damaged} damaged ({}).",
            names.join(", ")
        )
    } else {
        format!(
            "已导出，但有图片没能放进去：缺失 {missing} 张，损坏 {damaged} 张（{}）。",
            names.join("、")
        )
    })
}

impl NotesView {
    /// The archive is made from the saved note, so save first.
    pub(super) fn export(&mut self, id: u64, cx: &mut Context<Self>) {
        let a = self.appearance;
        self.want(id, Job::Save, cx);
        let Some(tab) = self.tab(id) else { return };
        let name = text::file_name(&tab.reading.title, a.label("笔记", "Note"));
        let chosen = cx.prompt_for_new_path(Path::new(""), Some(&name));
        let profile = self.profile.clone();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut path))) = chosen.await else {
                return;
            };
            if !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
            {
                let mut name = path.file_name().unwrap_or_default().to_owned();
                name.push(".zip");
                path.set_file_name(name);
            }
            // The dialog may have been open for a while.
            let note = loop {
                let state = this.update(cx, |view, _| {
                    view.tab(id).map(|tab| {
                        let settled = tab.progress.settled() && tab.frames.is_empty();
                        let saved = tab.saved_text.is_some() && !tab.progress.dirty();
                        (settled, tab.note, saved)
                    })
                });
                match state {
                    Ok(Some((true, note, true))) => break note,
                    // Saving failed, and that was said already.
                    Ok(Some((true, _, false))) => return,
                    Ok(Some((false, ..))) => {
                        cx.background_executor()
                            .timer(Duration::from_millis(100))
                            .await;
                    }
                    Ok(None) | Err(_) => return,
                }
            };
            let done = ask(&profile, cx, move |db| {
                store::export(db, note, path.clone())
            })
            .await;
            let _ = this.update(cx, |view, cx| match done {
                Ok(issues) => match omitted(&issues, a.english()) {
                    Some(message) => view.warn(message, cx),
                    None => view.tell(a.label("已导出。", "Exported."), cx),
                },
                Err(DbError::Conflict) => view.warn(
                    a.label(
                        "已有同名文件，没有覆盖它。请换个名字再导出。",
                        "A file with this name exists and was not replaced. Choose another name.",
                    ),
                    cx,
                ),
                Err(DbError::Invalid) => view.warn(
                    a.label(
                        "不能导出到这里，请选一个本机的文件夹。",
                        "Notes cannot be exported here. Choose a folder on this computer.",
                    ),
                    cx,
                ),
                Err(_) => view.warn(
                    a.label(
                        "导出失败，请稍后再试。",
                        "Export failed. Please try again later.",
                    ),
                    cx,
                ),
            });
        })
        .detach();
    }

    /// One edit, so undo brings the changes back.
    pub(super) fn revert(&mut self, id: u64, cx: &mut Context<Self>) {
        self.later(cx, move |view, window, cx| {
            let Some(tab) = view.tab(id) else { return };
            let Some(saved) = tab.saved_text.clone() else {
                return;
            };
            tab.editor.clone().update(cx, |editor, cx| {
                editor.replace(0..editor.text().len(), &saved, window, cx);
            });
            // Saved again, or the discarded text would return as a draft.
            cx.defer_in(window, move |view, _, cx| view.want(id, Job::Save, cx));
        });
    }

    pub(super) fn find_originals(&mut self, cx: &mut Context<Self>) {
        let profile = self.profile.clone();
        let a = self.appearance;
        self.opening = Some(cx.spawn(async move |this, cx| {
            let found = ask(&profile, cx, |db| store::originals(db)).await;
            let _ = this.update(cx, |view, cx| match found {
                Ok(found) if found.is_empty() => view.tell(
                    a.label("没有可以找回的原文。", "There is nothing to recover."),
                    cx,
                ),
                Ok(found) => {
                    let rows = found
                        .into_iter()
                        .map(|original| (preview::title(original.markdown()), original))
                        .collect();
                    view.popup = Some(Popup::Originals { rows, selected: 0 });
                    cx.notify();
                }
                Err(_) => view.warn(
                    a.label(
                        "现在读不出原文，请稍后再试。",
                        "Originals cannot be read now. Please try again later.",
                    ),
                    cx,
                ),
            });
        }));
    }

    pub(super) fn recover(
        &mut self,
        original: std::sync::Arc<iris_data::annotations::Original>,
        cx: &mut Context<Self>,
    ) {
        let profile = self.profile.clone();
        let a = self.appearance;
        cx.spawn(async move |this, cx| {
            let opened = ask(&profile, cx, move |db| store::restore(db, &original)).await;
            let _ = this.update(cx, |view, cx| match opened {
                Ok(opened) => {
                    let id = view.add(opened, true, cx);
                    view.activate(id, cx);
                    view.refresh_list(Duration::ZERO, cx);
                }
                Err(_) => view.warn(
                    a.label(
                        "没能找回这篇原文，文件没有改动。",
                        "This text could not be recovered. Its file was not changed.",
                    ),
                    cx,
                ),
            });
        })
        .detach();
    }
}
