//! Explicit, script-created dev profiles only. The shared plugin center
//! receives no test authority while browsing or reviewing.
mod installation;

use super::{Action, Desktop, Filters, Page, Snapshot, loading::Loading};
use gpui::{Context, EntityId, Window};
use iris_app::Phase;
use iris_base::rt::CancelToken;
use iris_plugin_host::install::InstallError;
use std::rc::Rc;

const STALE: &str = "窗口、测试资料或审核内容已变化，请重新核验。";
const UNAVAILABLE: &str = "无法访问测试资料，请检查独立审批和离线测试包。";
const INSTALLED: &str = "已安装测试包，未启用或授权。选择“功能…”可核对本窗的单次预览。";

pub(super) fn available(fixture: bool, page: &Snapshot) -> bool {
    fixture && page.allows_local() && !page.examples && page.directory.is_none()
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Target {
    window: EntityId,
    center: EntityId,
    scope: (u64, u64),
}

pub(super) struct Confirmation {
    target: Target,
    review: Box<installation::Review>,
    pub(super) summary: String,
}

fn problem(error: InstallError) -> &'static str {
    match error {
        InstallError::Stale => STALE,
        InstallError::Expired => "测试审批尚未生效或已过期，请重新生成测试材料。",
        InstallError::Revoked => "该测试版的信任已撤销，无法继续。",
        InstallError::Untrusted | InstallError::SourceChanged => {
            "测试公钥、来源、版本、签名或包摘要无法核验。"
        }
        InstallError::ReadOnly => "此测试入口仅支持无依赖、只声明通知权限的 Wasm 命令包。",
        InstallError::Pinned => "已固定此版本，未更新测试包。",
        InstallError::Conflict => "版本已安装或与保留的安装记录冲突，请使用独立的新测试资料。",
        _ => UNAVAILABLE,
    }
}

impl Desktop {
    fn offline_target(&self, cx: &Context<Self>) -> Option<Target> {
        if !self.is_dev_profile(cx)
            || self.player.phase() == Phase::Closed
            || self.choosing
            || self.plugin_owner().entity_id() != self.plugin_center.entity_id()
        {
            return None;
        }
        let client = self.profile.as_ref()?;
        Some(Target {
            window: cx.entity_id(),
            center: self.plugin_center.entity_id(),
            scope: (client.profile_id(), client.session_id()),
        })
    }

    pub(super) fn offline_action(
        &mut self,
        page: &Rc<Page>,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let target = self
            .offline_target(cx)
            .filter(|_| page.has(action))
            .ok_or(STALE)?;
        let scope = target.scope;
        let (store, trust) = self
            .plugin_center
            .read(cx)
            .fixture_installer(scope, &page.snapshot)
            .ok_or(STALE)?;
        if action == Action::RevokeInstall {
            let revoked = self.plugin_center.update(cx, |center, cx| {
                let revoked = center.revoke_fixture(scope, &page.snapshot);
                if revoked {
                    cx.notify();
                }
                revoked
            });
            if !revoked {
                return Err(STALE);
            }
            self.check_workspace(window, cx);
            self.check_contributions(window, cx);
            self.offline_list(
                "已撤销此测试版的信任，所有窗口的相关调用已停止。",
                window,
                cx,
            );
            return Ok(());
        }
        let panel = self.plugins.as_mut().ok_or(STALE)?;
        let (approved, label) = match action {
            Action::ReviewInstall if !page.reviewing() => (None, "正在核验离线测试包与独立公钥…"),
            Action::ApproveInstall => {
                let confirmation = panel
                    .install
                    .take()
                    .filter(|c| c.target == target)
                    .ok_or(STALE)?;
                (Some(confirmation.review), "正在复核并安装测试包…")
            }
            _ => return Err(STALE),
        };
        let cancel = CancelToken::new();
        let guard = cancel.clone();
        let work = self
            .profile
            .as_ref()
            .ok_or(STALE)?
            .submit(move |db| {
                if let Some(review) = approved {
                    review.install(db.profile(), &guard).map(|()| None)
                } else {
                    installation::Source::open(db.profile(), scope, store, trust, &guard).map(Some)
                }
            })
            .map_err(|_| UNAVAILABLE)?;
        panel.loading = Some(Loading {
            cancel: cancel.clone(),
            scope: Some(scope),
            label,
        });
        page.focus(Action::Close, window, cx);
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let result = match work.recv().await {
                Ok(Ok(Some(source))) if !cancel.is_cancelled() => {
                    let guard = cancel.clone();
                    cx.background_executor().spawn(async move {
                        source.review(&guard).map(|review| Some(Box::new(review)))
                    }).await
                }
                Ok(Ok(None)) => Ok(None),
                Ok(Err(error)) => Err(error),
                _ => Err(InstallError::Stale),
            };
            if !cancel.is_cancelled() {
                let _ = view.update_in(cx, |view, window, cx| {
                    view.finish_offline(target, &cancel, result, window, cx)
                });
            }
        })
        .detach();
        Ok(())
    }

    fn finish_offline(
        &mut self,
        target: Target,
        cancel: &CancelToken,
        result: Result<Option<Box<installation::Review>>, InstallError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.offline_target(cx);
        let Some(panel) = self.plugins.as_mut() else {
            return;
        };
        if !panel.loading.as_ref().is_some_and(|loading| {
            loading.scope == Some(target.scope) && loading.cancel.same_token(cancel)
        }) || cancel.is_cancelled()
        {
            return;
        }
        panel.loading = None;
        if current != Some(target)
            || self
                .plugin_center
                .read(cx)
                .fixture_installer(target.scope, &panel.page.snapshot)
                .is_none()
        {
            self.offline_list(STALE, window, cx);
            return;
        }
        match result {
            Err(error) => self.offline_list(problem(error), window, cx),
            Ok(None) => {
                self.offline_list(INSTALLED, window, cx);
                self.read_plugins(false, Some(INSTALLED), window, cx);
            }
            Ok(Some(review)) => {
                panel.install = Some(Confirmation {
                    target,
                    summary: review.summary(),
                    review,
                });
                panel.page = Page::run_page(
                    panel.page.snapshot.clone(),
                    None,
                    None,
                    vec![Action::Refresh, Action::Close, Action::ApproveInstall],
                    cx,
                );
                panel.page.focus(Action::Refresh, window, cx);
                cx.notify();
            }
        }
    }

    fn offline_list(&mut self, message: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let snapshot = self.plugin_owner().read(cx).snapshot(
            super::profile(self.mode),
            Filters::default(),
            None,
        );
        let fixture = self.is_dev_profile(cx);
        if let Some(panel) = self.plugins.as_mut() {
            panel.install = None;
            panel.page = Page::new(snapshot, Some(message), fixture, cx);
            panel.page.focus(Action::Refresh, window, cx);
            cx.notify();
        }
    }
}
