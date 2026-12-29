//! A read-only palette surface. Folder selection and the resulting report
//! belong to one window and profile session, never to a future import.
mod guide;
mod inspect;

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

    pub(super) fn can_preview_legacy(&self, cx: &App) -> bool {
        self.maintenance_access(cx) == Access::Standard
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
        if self.can_preview_legacy(cx)
            && self
                .profile
                .as_ref()
                .is_some_and(|client| owner == (client.profile_id(), client.session_id()))
        {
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
            self.present_prompt(title, body, Intent::Maintenance, window, cx);
            return;
        }
        let Some(client) = self.profile.clone().filter(|_| self.can_preview_legacy(cx)) else {
            return;
        };
        let owner = (client.profile_id(), client.session_id());
        let token = CancelToken::new();
        let body = self.appearance.label(
            "选择旧资料文件夹。只读预览，不会打开媒体或更改资料。按 Esc 取消。",
            "Choose the legacy profile folder. Preview opens no media and changes no data. Press Esc to cancel.",
        );
        self.present_prompt(
            title,
            body.into(),
            Intent::Transfer(Transfer(token.clone())),
            window,
            cx,
        );
        let selected = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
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
                    match client.submit(move |db| {
                        inspect::read(db, owner, &paths[0], topic, &guard, english)
                    }) {
                        Ok(reply) => reply.recv().await.unwrap_or(Err(Issue::Busy)),
                        Err(_) => Err(Issue::Busy),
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
                    Ok(text) => view.present_prompt(title, text, Intent::Maintenance, window, cx),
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
            legacy_preview: true,
            ..Menu::default()
        };
        let entries = Topic::ALL.map(Item::Maintenance);
        assert_eq!(rows(standard, Page::Maintenance, ""), entries);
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
                legacy_preview: false,
                ..standard
            },
        ] {
            assert!(rows(other, Page::Settings, "").contains(&Item::Page(Page::Guide)));
            assert!(rows(other, Page::Guide, "").contains(&Item::Page(Page::Maintenance)));
            for page in [Page::Commands, Page::Settings] {
                for query in ["backup 旧资料", "导入旧资料", "Import and recovery"] {
                    assert_eq!(rows(other, page, query), [Item::Page(Page::Maintenance)]);
                }
            }
            assert_eq!(rows(other, Page::Maintenance, ""), entries[..2]);
            assert!(entries[2..].iter().all(|item| !other.permits(*item)));
        }
    }
}
