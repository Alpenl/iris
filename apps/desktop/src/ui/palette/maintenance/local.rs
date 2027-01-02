//! A profile review remains valid only in the originating live command panel.
use super::{
    Access, Desktop, Intent, Topic, Transfer,
    backup::{self, Destination, Problem},
    inspect::{Issue, Operation},
};
use crate::profile::ProfileClient;
use gpui::{ClipboardItem, Context, PathPromptOptions, Window};
use iris_base::rt::CancelToken;
use iris_data::config::PreferenceBackup;

pub(in crate::ui::palette) enum Choice {
    Repair(usize),
    Reviewed {
        owner: (u64, u64),
        topic: Topic,
        operation: Operation,
    },
    CopyGuide(Topic),
    CopyParent {
        owner: (u64, u64),
        parent: String,
    },
    Backup {
        owner: (u64, u64),
        review: PreferenceBackup,
    },
}

impl Choice {
    pub(super) fn intent(self) -> Intent {
        Intent::MaintenanceAction(Some(Box::new(self)))
    }

    pub(in crate::ui::palette) fn label(&self, en: bool) -> &'static str {
        let (zh, eng) = match self {
            Self::Repair(_) => ("确认修复", "Confirm repair"),
            Self::Reviewed { operation, .. } => operation.label(),
            Self::CopyGuide(_) => ("复制说明", "Copy instructions"),
            Self::CopyParent { .. } => ("复制父目录", "Copy parent folder"),
            Self::Backup { .. } => ("选择空目录", "Choose empty folder"),
        };
        if en { eng } else { zh }
    }
}

impl Desktop {
    pub(super) fn review_local_profile(
        &mut self,
        topic: Topic,
        client: ProfileClient,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = (client.profile_id(), client.session_id());
        let en = self.appearance.english();
        let title = topic.title(en);
        let token = CancelToken::new();
        self.present_prompt(
            title,
            self.appearance
                .label("正在核对当前资料…", "Checking this profile…")
                .into(),
            Intent::Transfer(Transfer(token.clone())),
            window,
            cx,
        );
        let guard = token.clone();
        let pending = client.submit(move |db| backup::review(db, owner, topic, &guard, en));
        cx.spawn_in(window, async move |view, cx| {
            let result = match pending {
                Ok(reply) => reply.recv().await.unwrap_or(Err(Problem::Busy)),
                Err(_) => Err(Problem::Busy),
            };
            let _ = view.update_in(cx, |view, window, cx| {
                if !view.preview_current(&token, owner, window, cx) {
                    return;
                }
                match result {
                    Ok((body, choice)) => {
                        view.present_prompt(title, body, choice.intent(), window, cx)
                    }
                    Err(problem) => view.present_prompt(
                        title,
                        problem.label(en).into(),
                        Intent::Maintenance,
                        window,
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub(in crate::ui::palette) fn apply_maintenance(
        &mut self,
        choice: Choice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let en = self.appearance.english();
        let copy = match choice {
            Choice::Repair(index) => {
                self.commit_repair(index, window, cx);
                return;
            }
            Choice::Reviewed {
                owner,
                topic,
                operation,
            } if self.maintenance_owner(owner, cx) => {
                self.commit_maintenance(owner, topic, operation, window, cx);
                return;
            }
            Choice::CopyGuide(topic) if self.maintenance_access(cx) != Access::Restricted => {
                topic.instructions(en)
            }
            Choice::CopyParent { owner, parent } if self.maintenance_owner(owner, cx) => {
                Some(parent)
            }
            Choice::Backup { owner, review } if self.maintenance_owner(owner, cx) => {
                if let Some(client) = self.profile.clone() {
                    self.pick_preference_backup(client, review, window, cx);
                    return;
                }
                None
            }
            _ => None,
        };
        let message = if let Some(text) = copy {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.appearance
                .label("已复制到剪贴板。", "Copied to clipboard.")
        } else {
            Problem::Changed.label(en)
        };
        self.end_prompt(false, Some(message), window, cx);
    }

    fn commit_maintenance(
        &mut self,
        owner: (u64, u64),
        topic: Topic,
        operation: Operation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.profile.clone() else {
            return;
        };
        let ticket = std::rc::Rc::new(());
        let cancel = matches!(operation, Operation::Archive(_)).then(CancelToken::new);
        let retiring_damaged_notes = matches!(operation, Operation::RetireDamagedNotes);
        self.present_prompt(
            topic.title(self.appearance.english()),
            self.appearance
                .label(
                    "正在核对并写入，此步骤无法取消。",
                    "Verifying and saving. This step cannot be cancelled.",
                )
                .into(),
            Intent::ApplyingMaintenance {
                ticket: ticket.clone(),
                _cancel: cancel.clone().map(Transfer),
            },
            window,
            cx,
        );
        let job = match operation {
            Operation::Preferences(plan) => {
                let request = self.import_preferences(*plan, cx);
                cx.spawn(async move |_, _| {
                    request.map_err(|_| Issue::Busy)?.await.map_err(Issue::from)
                })
            }
            Operation::Archive(mut plan) => {
                let stage_cancel = cancel.unwrap_or_else(CancelToken::new);
                cx.spawn(async move |_, cx| {
                    let checked = {
                        let plan_ref = plan;
                        let pending = client.submit(move |db| {
                            let res = super::inspect::verify_archive_live(db, owner, &plan_ref);
                            (res, plan_ref)
                        });
                        let (res, returned) = pending
                            .map_err(|_| Issue::Busy)?
                            .recv()
                            .await
                            .map_err(|_| Issue::Busy)?;
                        plan = returned;
                        res
                    };
                    checked?;
                    let staged = cx
                        .background_executor()
                        .spawn(async move {
                            plan.stage_files(&stage_cancel)
                                .map_err(super::inspect::archive_issue)?;
                            Ok::<_, Issue>(plan)
                        })
                        .await?;
                    let pending = client
                        .submit(move |db| super::inspect::publish_archive(db, owner, *staged));
                    pending
                        .map_err(|_| Issue::Busy)?
                        .recv()
                        .await
                        .map_err(|_| Issue::Busy)?
                })
            }
            operation => {
                let pending = client.submit(move |db| operation.commit(owner, db));
                cx.spawn(async move |_, _| {
                    pending
                        .map_err(|_| Issue::Busy)?
                        .recv()
                        .await
                        .map_err(|_| Issue::Busy)?
                })
            }
        };
        cx.spawn_in(window, async move |view, cx| {
            let result = job.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if !matches!(
                    view.palette.as_ref().and_then(|p| p.prompt.as_ref()).map(|p| &p.intent),
                    Some(Intent::ApplyingMaintenance { ticket: current, .. }) if std::rc::Rc::ptr_eq(current, &ticket)
                ) {
                    return;
                }
                let en = view.appearance.english();
                let message = if !view.maintenance_owner(owner, cx) {
                    Issue::Changed.text(en)
                } else if let Err(issue) = result {
                    issue.text(en)
                } else if retiring_damaged_notes {
                    view.refresh_note_history(cx);
                    view.appearance.label(
                        "已移除损坏的笔记索引，磁盘原件未改动。现在可以重新备份资料库。",
                        "Retired damaged note records. Files on disk were left untouched. You can back up the library now.",
                    )
                } else if topic == Topic::Archive {
                    view.appearance.label(
                        "已备份资料库和作品。请妥善保管副本，媒体和偏好需另存。",
                        "Library and works backed up. Keep the copy private. Save media and preferences separately.",
                    )
                } else if topic == Topic::RepairWorks {
                    view.refresh_note_history(cx);
                    view.appearance.label(
                        "已补回匹配记录的缺失原件，资料库和已有文件未改动。",
                        "Recovered missing originals for matching records. The database and existing files are unchanged.",
                    )
                } else if topic == Topic::Note {
                    view.refresh_note_history(cx);
                    view.appearance.label("已导入。可在笔记历史中查看。", "Imported. Open note history to review it.")
                } else if matches!(topic, Topic::Queue | Topic::Recent) {
                    view.appearance.label(
                        "已导入。可在图库的“保存的列表”中查看。当前播放和旧版原件不变。",
                        "Imported. Open Gallery > Saved lists to review it. Playback and legacy originals are unchanged.",
                    )
                } else {
                    view.appearance.label("已导入当前资料。旧版原件未改动。", "Imported into this profile. Legacy originals are unchanged.")
                };
                view.present_prompt(topic.title(en), message.into(), Intent::Maintenance, window, cx);
            });
        }).detach();
    }

    fn pick_preference_backup(
        &mut self,
        client: ProfileClient,
        review: PreferenceBackup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = (client.profile_id(), client.session_id());
        let token = CancelToken::new();
        let en = self.appearance.english();
        let title = self
            .appearance
            .label("备份已保存的偏好", "Back up saved preferences");
        let bytes = review.write_bytes();
        self.present_prompt(
            title,
            self.appearance
                .label("正在处理本次备份…", "Processing this backup…")
                .into(),
            Intent::Transfer(Transfer(token.clone())),
            window,
            cx,
        );
        let selected = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(self.appearance.label("在此备份", "Back up here").into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = match selected.await {
                Ok(Ok(Some(paths))) if paths.len() == 1 => {
                    if !view
                        .update_in(cx, |view, window, cx| {
                            view.preview_current(&token, owner, window, cx)
                        })
                        .unwrap_or(false)
                    {
                        return;
                    }
                    let guard = token.clone();
                    let target = cx
                        .background_executor()
                        .spawn(async move { Destination::capture(&paths[0], &guard) })
                        .await;
                    if !view
                        .update_in(cx, |view, window, cx| {
                            view.preview_current(&token, owner, window, cx)
                        })
                        .unwrap_or(false)
                    {
                        return;
                    }
                    let guard = token.clone();
                    match target {
                        Ok(destination) => {
                            let pending = client
                                .submit(move |db| destination.save(db, owner, review, &guard));
                            match pending {
                                Ok(reply) => reply.recv().await.unwrap_or(Err(Problem::Busy)),
                                Err(_) => Err(Problem::Busy),
                            }
                        }
                        Err(problem) => Err(problem),
                    }
                }
                Ok(Ok(None)) => Err(Problem::Cancelled),
                _ => Err(Problem::Destination),
            };
            let _ = view.update_in(cx, |view, window, cx| {
                if !view.preview_current(&token, owner, window, cx) {
                    return;
                }
                let body = match result {
                    Ok(()) => saved(bytes, en),
                    Err(problem) => problem.label(en).to_owned(),
                };
                view.present_prompt(title, body, Intent::Maintenance, window, cx);
            });
        })
        .detach();
    }
}

fn saved(bytes: u64, en: bool) -> String {
    let name = PreferenceBackup::FILE;
    if en {
        format!(
            "Saved {name} · {bytes} bytes in the selected folder.\n\nKeep it with your local backups. To restore missing preferences in this profile, read How to back up, repair and restore."
        )
    } else {
        format!(
            "已在所选目录新建 {name}，共 {bytes} 字节。\n\n请妥善保管副本。如需补回原资料中缺失的偏好，请查看“如何备份、修补与恢复”。"
        )
    }
}
