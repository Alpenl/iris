//! A profile review remains valid only in the originating live command panel.
use super::{
    Access, Desktop, Intent, Topic, Transfer,
    backup::{self, Destination, Problem},
};
use crate::profile::ProfileClient;
use gpui::{ClipboardItem, Context, PathPromptOptions, Window};
use iris_base::rt::CancelToken;
use iris_data::config::PreferenceBackup;

pub(in crate::ui::palette) enum Choice {
    Repair(usize),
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
        match (self, en) {
            (Self::Repair(_), false) => "确认修复",
            (Self::Repair(_), true) => "Confirm repair",
            (Self::CopyGuide(_), false) => "复制说明",
            (Self::CopyGuide(_), true) => "Copy instructions",
            (Self::CopyParent { .. }, false) => "复制父目录",
            (Self::CopyParent { .. }, true) => "Copy parent folder",
            (Self::Backup { .. }, false) => "选择空目录…",
            (Self::Backup { .. }, true) => "Choose empty folder…",
        }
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
