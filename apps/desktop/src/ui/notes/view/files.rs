//! Exporting, going back to the saved text, and finding lost originals.
use super::super::{preview, store};
use super::{BUSY_PAUSE, BUSY_TRIES, NotesView, ask, ask_once, popup::Popup, progress::Job, text};
use gpui::Context;
use iris_data::{annotations::FrameIssue, db::DbError};
use std::{path::Path, sync::Arc, time::Duration};

pub(super) fn omitted(issues: &[FrameIssue], english: bool) -> Option<String> {
    if issues.is_empty() {
        return None;
    }
    let missing = issues
        .iter()
        .filter(|i| matches!(i, FrameIssue::Missing(_)))
        .count();
    let damaged = issues.len() - missing;
    let names: Vec<_> = issues
        .iter()
        .map(|(FrameIssue::Missing(d) | FrameIssue::Damaged(d))| {
            d.char_indices()
                .nth(8)
                .map_or(d.as_str(), |(at, _)| &d[..at])
        })
        .collect();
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
    pub(super) fn export(&mut self, id: u64, cx: &mut Context<Self>) {
        let a = self.appearance;
        self.want(id, Job::Save, cx);
        let Some(tab) = self.tab_mut(id) else { return };
        let selected = Arc::downgrade(tab.exporting.insert(Arc::new(())));
        let work = tab.work.clone();
        let name = text::file_name(&tab.reading.title, a.label("笔记", "Note"));
        let (chosen, profile) = (
            cx.prompt_for_new_path(Path::new(""), Some(&name)),
            self.profile.clone(),
        );
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut path))) = chosen.await else {
                return;
            };
            if !path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
                && let Some(file_name) = path.file_name()
            {
                let mut name = file_name.to_owned();
                name.push(".zip");
                path.set_file_name(name);
            }
            if selected.strong_count() == 0 {
                return;
            }
            let destination = cx
                .background_executor()
                .spawn(async move { store::Export::selected(&path).map(Arc::new) })
                .await;
            let done = loop {
                if selected.strong_count() == 0 {
                    return;
                }
                let state = this.read_with(cx, |v, _| {
                    let tab = v.tab(id)?;
                    Some((
                        tab.progress.settled() && tab.frames.is_empty() && tab.reverting.is_none(),
                        tab.saved_text.is_some() && !tab.progress.dirty(),
                    ))
                });
                match state {
                    Ok(Some((true, true))) => {
                        let out = match destination {
                            Ok(out) => out,
                            Err(e) => break Err(e),
                        };
                        let mut tries = 0;
                        break loop {
                            let prep_out = Arc::clone(&out);
                            let prep_work = work.clone();
                            let prep_active = selected.clone();
                            let prepared = match ask(&profile, cx, move |db| {
                                prep_out.prepare(db, &prep_work, || prep_active.strong_count() != 0)
                            })
                            .await
                            {
                                Ok(prepared) => prepared,
                                Err(e) => break Err(e),
                            };
                            let stage_out = Arc::clone(&out);
                            let stage_active = selected.clone();
                            let staged = match cx
                                .background_executor()
                                .spawn(async move {
                                    stage_out.stage(prepared, || stage_active.strong_count() != 0)
                                })
                                .await
                            {
                                Ok(staged) => staged,
                                Err(e) => break Err(e),
                            };
                            let pub_out = Arc::clone(&out);
                            let pub_active = selected.clone();
                            match ask_once(&profile, move |db| {
                                pub_out.publish(db, staged, || pub_active.strong_count() != 0)
                            })
                            .await
                            {
                                Err(DbError::Busy)
                                    if tries < BUSY_TRIES && selected.strong_count() != 0 =>
                                {
                                    tries += 1;
                                    cx.background_executor().timer(BUSY_PAUSE).await;
                                }
                                result => break result,
                            }
                        };
                    }
                    Ok(Some((false, ..))) => {
                        cx.background_executor().timer(Duration::from_millis(100)).await;
                    }
                    _ => return,
                }
            };
            if selected.strong_count() == 0 {
                return;
            }
            let _ = this.update(cx, |v, cx| match done {
                Ok(issues) => match omitted(&issues, v.appearance.english()) {
                    Some(msg) => v.warn(msg, cx),
                    None => v.tell("已导出。", "Exported.", cx),
                },
                Err(e) => {
                    let (zh, en) = match e {
                        DbError::Conflict => (
                            "已有同名文件，没有覆盖它。请换个名字再导出。",
                            "A file with this name exists and was not replaced. Choose another name.",
                        ),
                        DbError::Invalid => (
                            "不能导出到这里，请选一个本机的文件夹。",
                            "Notes cannot be exported here. Choose a folder on this computer.",
                        ),
                        DbError::Stale => (
                            "笔记或导出位置已经改变。请重新核对后再导出。",
                            "The note or folder changed. Check your selection and export again.",
                        ),
                        _ => ("导出失败，请稍后再试。", "Export failed. Please try again later."),
                    };
                    v.warn_l(zh, en, cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn revert(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some((work, editor, expected_rev)) = self.tab(id).and_then(|tab| {
            (tab.saved_text.is_some()
                && tab.progress.idle()
                && tab.reverting.is_none()
                && !tab.damaged)
                .then(|| {
                    let rev = tab.editor.read(cx).revision();
                    (tab.work.clone(), tab.editor.clone(), rev)
                })
        }) else {
            return;
        };
        if let Some(tab) = self.tab_mut(id) {
            tab.pause = None;
            tab.exporting = None;
        }
        let task = self.run_db(
            cx,
            move |db| store::revert(db, &work),
            move |v, reverted, cx| {
                if let Some(tab) = v.tab_mut(id) {
                    tab.reverting = None;
                }
                match reverted {
                    Ok(opened) => {
                        let may_apply = v.tab(id).is_some_and(|tab| {
                            super::tabs::revert_may_apply(
                                tab.progress.idle(),
                                tab.closing,
                                tab.damaged,
                                tab.editor.read(cx).revision(),
                                expected_rev,
                            )
                        });
                        if may_apply {
                            editor.update(cx, |e, cx| {
                                e.replace(0..e.text().len(), &opened.text, cx);
                            });
                            let (rev, committed) = {
                                let e = editor.read(cx);
                                (e.revision(), e.committed_text().into_owned())
                            };
                            if let Some(tab) = v.tab_mut(id) {
                                tab.work = opened.work;
                                tab.key = opened.key;
                                tab.saved_text = Some(committed.clone().into());
                                tab.progress = super::progress::Progress::opened(rev, true, true);
                                tab.reading = text::Reading::of(&committed);
                                tab.frames.clear();
                                tab.pause = None;
                                tab.closing = false;
                                tab.damaged = false;
                                tab.exporting = None;
                            }
                            v.bump_content();
                            if v.active == Some(id) {
                                v.bump_marks();
                                v.sync_page(cx);
                                v.refresh_related(cx);
                            }
                            v.refresh_list(Duration::ZERO, cx);
                            v.refresh_mentions(false, cx);
                        }
                    }
                    Err(DbError::Corrupt) => {
                        if let Some(tab) = v.tab_mut(id) {
                            tab.damaged = true;
                            v.select(id, cx);
                        }
                    }
                    Err(_) => v.warn_l(
                        "无法读取上次保存的内容，已保留当前文字。",
                        "The saved text could not be read. Your current text was kept.",
                        cx,
                    ),
                }
                v.drive(id, cx);
                v.answer_flushes(cx);
                cx.notify();
            },
        );
        if let Some(tab) = self.tab_mut(id) {
            tab.reverting = Some(task);
        }
    }

    pub(super) fn find_originals(&mut self, cx: &mut Context<Self>) {
        self.opening = Some(self.run_db(
            cx,
            |db| store::originals(db),
            |v, found, cx| match found {
                Ok(found) if found.is_empty() => {
                    v.tell("没有可以找回的原文。", "There is nothing to recover.", cx)
                }
                Ok(found) => {
                    let rows = found
                        .into_iter()
                        .map(|o| (preview::title(o.markdown()), o))
                        .collect();
                    v.popup = Some(Popup::Originals { rows, selected: 0 });
                    cx.notify();
                }
                Err(_) => v.warn_l(
                    "现在读不出原文，请稍后再试。",
                    "Originals cannot be read now. Please try again later.",
                    cx,
                ),
            },
        ));
    }

    pub(super) fn recover(
        &mut self,
        original: std::sync::Arc<iris_data::annotations::Original>,
        cx: &mut Context<Self>,
    ) {
        self.run_db(
            cx,
            move |db| store::restore(db, &original),
            |v, opened, cx| match opened {
                Ok(opened) => {
                    v.open_tab(opened, true, cx);
                    v.refresh_list(Duration::ZERO, cx);
                }
                Err(_) => v.warn_l(
                    "没能找回这篇原文，文件没有改动。",
                    "This text could not be recovered. Its file was not changed.",
                    cx,
                ),
            },
        )
        .detach();
    }
}
