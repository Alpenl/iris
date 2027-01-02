//! Explicit, window-local maintenance. Reviews never write and do not
//! survive cancellation, a window change or a change of profile.
mod backup;
mod guide;
mod inspect;
mod local;

use super::{
    Desktop, Page,
    prompt::{Intent, Transfer},
};
use crate::startup::Mode;
use gpui::{App, Context, PathPromptOptions, Window};
use guide::Access;
pub(super) use guide::Topic;
use inspect::Issue;
use iris_base::rt::CancelToken;
pub(super) use local::Choice;

impl Desktop {
    fn maintenance_access(&self, cx: &App) -> Access {
        Access::for_window(
            self.mode == Mode::Normal,
            self.reference.is_none(),
            self.profile.as_ref().map(|client| client.persistent()),
            self.selected_profile_portable(cx),
        )
    }

    pub(super) fn maintenance_tip(&self, cx: &App) -> &'static str {
        self.maintenance_access(cx).tip(self.appearance.english())
    }

    pub(super) fn can_maintain_profile(&self, cx: &App) -> bool {
        self.maintenance_access(cx) == Access::Standard
    }

    fn maintenance_owner(&self, owner: (u64, u64), cx: &App) -> bool {
        self.can_maintain_profile(cx)
            && self
                .profile
                .as_ref()
                .is_some_and(|client| owner == (client.profile_id(), client.session_id()))
    }

    fn preview_current(
        &mut self,
        token: &CancelToken,
        owner: (u64, u64),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.still_picking(token, window, cx) {
            return false;
        }
        if self.maintenance_owner(owner, cx) {
            return true;
        }
        let text = Issue::Changed.text(self.appearance.english());
        self.end_prompt(false, Some(text), window, cx);
        false
    }

    pub(super) fn open_maintenance(
        &mut self,
        topic: Topic,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .palette
            .as_ref()
            .is_none_or(|p| p.page != Page::Maintenance)
        {
            return;
        }
        let english = self.appearance.english();
        let title = topic.title(english);
        if let Some(body) = topic.instructions(english) {
            let intent = if self.maintenance_access(cx) == Access::Restricted {
                Intent::Maintenance
            } else {
                Choice::CopyGuide(topic).intent()
            };
            self.present_prompt(title, body, intent, window, cx);
            return;
        }
        let Some(client) = self
            .profile
            .clone()
            .filter(|_| self.can_maintain_profile(cx))
        else {
            return;
        };
        if matches!(topic, Topic::Location | Topic::Backup) {
            self.review_local_profile(topic, client, window, cx);
            return;
        }
        let owner = (client.profile_id(), client.session_id());
        let token = CancelToken::new();
        let note = topic == Topic::Note;
        let body = match topic {
            Topic::Note => self.appearance.label(
                "选择旧版 notes 目录中的一篇 .md 笔记。只读预览，按 Esc 取消。",
                "Choose a .md file from the old notes folder. Read-only preview. Esc cancels.",
            ),
            Topic::Archive => self.appearance.label(
                "请选择独立空目录，或上次中断时的备份目录。核对后再确认。",
                "Choose a separate empty folder or one from an interrupted backup. Review before saving.",
            ),
            Topic::RepairWorks => self.appearance.label(
                "请选择当前资料的备份目录。核对后仅补回缺失原件。",
                "Choose this profile's backup folder. Only missing originals can be recovered.",
            ),
            _ => self.appearance.label(
                "选择旧资料文件夹。只读预览，不会打开媒体或更改资料。按 Esc 取消。",
                "Choose the legacy profile folder. Preview opens no media and changes no data. Press Esc to cancel.",
            ),
        };
        self.present_prompt(
            title,
            body.into(),
            Intent::Transfer(Transfer(token.clone())),
            window,
            cx,
        );
        let selected = cx.prompt_for_paths(PathPromptOptions {
            files: note,
            directories: !note,
            multiple: false,
            prompt: Some(self.appearance.label("只读预览", "Preview only").into()),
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
                    if topic == Topic::Archive {
                        let chosen = paths[0].clone();
                        let snap_path = chosen.clone();
                        let snap_guard = guard.clone();
                        let snapshot = match client.submit(move |db| {
                            inspect::snapshot_archive(db, owner, &snap_path, &snap_guard)
                        }) {
                            Ok(reply) => reply.recv().await.unwrap_or(Err(Issue::Busy)),
                            Err(_) => Err(Issue::Busy),
                        };
                        match snapshot {
                            Ok((snapshot, folder)) => {
                                let prep_guard = guard.clone();
                                let prepared = cx
                                    .background_executor()
                                    .spawn(async move { snapshot.prepare(&prep_guard) })
                                    .await;
                                match prepared {
                                    Ok(plan) => match client.submit(move |db| {
                                        inspect::finish_archive_review(
                                            db, owner, &chosen, &folder, plan, &guard, english,
                                        )
                                    }) {
                                        Ok(reply) => reply.recv().await.unwrap_or(Err(Issue::Busy)),
                                        Err(_) => Err(Issue::Busy),
                                    },
                                    Err(_) if guard.is_cancelled() => Err(Issue::Cancelled),
                                    Err(iris_data::db::DbError::Corrupt) => {
                                        match client.submit(move |db| {
                                            inspect::review_damaged_notes_for_archive(
                                                db, owner, &guard, english,
                                            )
                                        }) {
                                            Ok(reply) => {
                                                reply.recv().await.unwrap_or(Err(Issue::Busy))
                                            }
                                            Err(_) => Err(Issue::Busy),
                                        }
                                    }
                                    Err(err) => Err(inspect::archive_issue(err)),
                                }
                            }
                            Err(issue) => Err(issue),
                        }
                    } else {
                        match client.submit(move |db| {
                            inspect::read(db, owner, &paths[0], topic, &guard, english)
                        }) {
                            Ok(reply) => reply.recv().await.unwrap_or(Err(Issue::Busy)),
                            Err(_) => Err(Issue::Busy),
                        }
                    }
                }
                Ok(Ok(None)) => Err(Issue::Cancelled),
                _ => Err(Issue::Folder),
            };
            let _ = view.update_in(cx, |view, window, cx| {
                if !view.preview_current(&token, owner, window, cx) {
                    return;
                }
                match result {
                    Ok((text, operation)) => {
                        let intent = operation.map_or(Intent::Maintenance, |operation| {
                            Choice::Reviewed {
                                owner,
                                topic,
                                operation,
                            }
                            .intent()
                        });
                        view.present_prompt(title, text, intent, window, cx);
                    }
                    Err(issue) => view.end_prompt(false, Some(issue.text(english)), window, cx),
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Item, Menu, results};
    use super::{Page, Topic};
    use crate::ui::windows::ReferenceMode;
    use iris_app::shortcuts::{Content, Keymap};

    #[test]
    fn guides_are_searchable_but_stale_picker_rows_cannot_grant_access() {
        let map = Keymap::default();
        let rows = |menu, page, query: &str| {
            results(menu, page, Content::Idle, &map, query, |_| false)
                .into_iter()
                .map(|row| row.item)
                .collect::<Vec<_>>()
        };
        let standard = Menu {
            normal: true,
            profile: true,
            profile_maintenance: true,
            ..Menu::default()
        };
        let entries = Topic::ALL.map(Item::Maintenance);
        assert_eq!(rows(standard, Page::Maintenance, ""), entries);
        for (query, topic) in [
            ("备份偏好", Topic::Backup),
            ("profile location", Topic::Location),
            ("资料目录", Topic::Location),
            ("恢复设置", Topic::Recovery),
            ("导入笔记", Topic::Note),
            ("导入进度", Topic::Progress),
            ("导入最近打开", Topic::Recent),
            ("备份资料库", Topic::Archive),
            ("找回作品", Topic::RepairWorks),
        ] {
            assert_eq!(
                rows(standard, Page::Maintenance, query),
                [Item::Maintenance(topic)]
            );
        }
        for other in [
            Menu::default(),
            Menu {
                normal: false,
                ..standard
            },
            Menu {
                profile: false,
                ..standard
            },
            Menu {
                reference: Some(ReferenceMode::Play),
                ..standard
            },
            Menu {
                reference: Some(ReferenceMode::Preview),
                ..standard
            },
            Menu {
                profile_maintenance: false,
                ..standard
            },
        ] {
            assert!(rows(other, Page::Commands, "").contains(&Item::Page(Page::Guide)));
            assert!(rows(other, Page::Guide, "").contains(&Item::Page(Page::Maintenance)));
            for query in "backup 旧资料|导入旧资料|Import and recovery|资料位置|备份偏好|恢复设置|profile location".split('|') {
                assert_eq!(rows(other, Page::Commands, query), [Item::Page(Page::Maintenance)]);
            }
            assert_eq!(rows(other, Page::Maintenance, ""), entries[..2]);
            assert!(entries[2..].iter().all(|item| !other.permits(*item)));
        }
    }
}
