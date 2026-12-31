//! Native package review and removal. Only an explicitly isolated dev profile
//! can enter the fixture branch. Neither file picker imports a trust root.
pub(super) mod bundled;
#[cfg(all(feature = "devtools", not(test)))]
mod installation;
#[cfg(all(feature = "devtools", test))]
pub(in crate::ui::plugins) mod installation;
mod package;
mod store;

use super::{Action, Desktop, Filters, Page, Snapshot, loading::Loading};
use gpui::{Context, EntityId, PathPromptOptions, Window};
use iris_app::Phase;
use iris_base::rt::CancelToken;
use iris_plugin_host::{
    catalog::{CatalogError, LocalTrust, bundled::Bundled},
    install::{InstallError, InstallStore},
};
use package::Management;
use std::{path::PathBuf, rc::Rc};
use store::Scope;

const STALE: &str = "窗口、资料或审核内容已变化，请重新核验。";
const UNAVAILABLE: &str = "无法访问本机安装记录，请检查资料后刷新。";
const REVOKE_FAILED: &str =
    "已停止本次会话的相关功能，但撤销记录未能保存。请在退出前刷新并重试撤销。";

fn local(page: &Snapshot) -> bool {
    page.allows_local() && !page.examples && page.directory.is_none()
}

#[cfg(feature = "devtools")]
pub(super) fn available(fixture: bool, page: &Snapshot) -> bool {
    fixture && local(page)
}

pub(super) fn ordinary(fixture: bool, page: &Snapshot) -> bool {
    !fixture && local(page)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Target {
    window: EntityId,
    center: EntityId,
    scope: Scope,
    fixture: bool,
}

impl Target {
    fn problem(self, error: InstallError) -> &'static str {
        #[cfg(feature = "devtools")]
        if self.fixture {
            return installation::problem(error);
        }
        match error {
            InstallError::Stale => STALE,
            InstallError::Expired => "审批尚未生效或已过期。请取得适用于此版本的新审核记录。",
            InstallError::Revoked => "此版本、发布者或来源已撤销，无法安装。",
            InstallError::Untrusted => {
                "没有匹配的签名审批。请使用附带该版本签名清单的受信播放器，或先联网核验社区版本。包内公钥不能授权安装。"
            }
            InstallError::SourceChanged => "发行来源与已安装版本不符，已停止更新。",
            InstallError::Pinned => "此版本已固定。请先在插件中心取消固定。",
            InstallError::Conflict => {
                "同一版本已安装、与保留记录冲突或版本较旧。请核对原发行文件。"
            }
            InstallError::Archive
            | InstallError::Asset
            | InstallError::Manifest(_)
            | InstallError::Limit => {
                "插件包不完整、超限或与本机不兼容。请选择有效的 .irisplugin 文件。"
            }
            InstallError::UnsafePath => "无法安全打开此文件，请使用本机普通文件。",
            _ => UNAVAILABLE,
        }
    }
}

enum Source {
    Archive(package::Source, PathBuf),
    #[cfg(feature = "devtools")]
    Fixture(installation::Source),
}

impl Source {
    fn review(self, cancel: &CancelToken) -> store::Result<Review> {
        match self {
            Self::Archive(source, path) => source
                .review(&path, cancel)
                .map(Box::new)
                .map(Review::Package),
            #[cfg(feature = "devtools")]
            Self::Fixture(source) => source.review(cancel).map(Box::new).map(Review::Fixture),
        }
    }
}

enum Review {
    Package(Box<package::Review>),
    #[cfg(feature = "devtools")]
    Fixture(Box<installation::Review>),
}

impl Review {
    fn apply(
        self,
        profile: &iris_data::Profile,
        cancel: &CancelToken,
    ) -> store::Result<&'static str> {
        match self {
            Self::Package(review) => review.apply(profile, cancel),
            #[cfg(feature = "devtools")]
            Self::Fixture(review) => review
                .install(profile, cancel)
                .map(|()| installation::INSTALLED),
        }
    }
}

pub(super) struct Confirmation {
    target: Target,
    review: Review,
    pub(super) summary: String,
    pub(super) title: &'static str,
    pub(super) confirm: &'static str,
    pub(super) destructive: bool,
}

enum Finished {
    Bundled(Result<Bundled, CatalogError>),
    Reviewed(Review),
    Applied(&'static str),
    Cancelled,
}

impl Desktop {
    fn offline_target(&self, cx: &Context<Self>) -> Option<Target> {
        if self.player.phase() == Phase::Closed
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
            #[cfg(feature = "devtools")]
            fixture: self.is_dev_profile(cx),
            #[cfg(not(feature = "devtools"))]
            fixture: false,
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
            .installer(scope, &page.snapshot)
            .ok_or(UNAVAILABLE)?;
        if action == Action::ApproveInstall {
            let pending = self
                .plugins
                .as_mut()
                .and_then(|panel| panel.install.take())
                .filter(|c| c.target == target)
                .ok_or(STALE)?;
            return self.apply_offline(target, page, pending.review, window, cx);
        }
        if page.reviewing() {
            return Err(STALE);
        }
        #[cfg(feature = "devtools")]
        if available(target.fixture, &page.snapshot) {
            return match action {
                Action::ReviewInstall => self.pick_offline(target, store, trust, window, cx),
                Action::RevokeInstall => {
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
                    self.check_script_panel(window, cx);
                    self.offline_list(
                        "已撤销此测试版的信任，所有窗口的相关调用已停止。",
                        window,
                        cx,
                    );
                    Ok(())
                }
                _ => Err(STALE),
            };
        }
        if !ordinary(target.fixture, &page.snapshot) {
            return Err(STALE);
        }
        let management = match action {
            Action::InspectBundled => return self.inspect_bundled(target, window, cx),
            Action::ReviewPackage => return self.pick_offline(target, store, trust, window, cx),
            Action::ReviewPin => Management::Pin,
            Action::ReviewUninstall => Management::Uninstall,
            Action::ReviewRevocation => Management::Revoke,
            _ => return Err(STALE),
        };
        let prior = self
            .plugin_center
            .read(cx)
            .selected_release(scope, &page.snapshot)
            .ok_or(STALE)?;
        if management == Management::Revoke
            && iris_base::semver::parse_semver(prior.version())
                .is_none_or(|version| version.to_string() != prior.version())
        {
            return Err("本机记录没有可核验的完整版本号。此记录不能授权安装，可选择卸载。");
        }
        let review = package::Review::manage(scope, store.ok_or(STALE)?, trust, prior, management);
        self.show_offline(target, Review::Package(Box::new(review)), window, cx);
        Ok(())
    }

    fn pick_offline(
        &mut self,
        target: Target,
        store: Option<InstallStore>,
        trust: LocalTrust,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let client = self.profile.clone().ok_or(STALE)?;
        let picker = (!target.fixture).then(|| {
            cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("核验离线插件包 .irisplugin".into()),
            })
        });
        let cancel = self.offline_loading(target, "正在核验离线包和独立审批…", window, cx)?;
        let scope = target.scope;
        cx.spawn_in(window, async move |view, cx| {
            let result = async {
                let path = if let Some(picker) = picker {
                    match picker.await {
                        Ok(Ok(Some(mut paths))) if paths.len() == 1 => paths.pop(),
                        Ok(Ok(None)) => return Ok(Finished::Cancelled),
                        _ => return Err("无法选择插件包。"),
                    }
                } else {
                    None
                };
                if cancel.is_cancelled() {
                    return Err(STALE);
                }
                let guard = cancel.clone();
                let opened = client
                    .submit(move |db| {
                        #[cfg(feature = "devtools")]
                        if target.fixture {
                            return installation::Source::open(
                                db.profile(),
                                scope,
                                store,
                                trust,
                                &guard,
                            )
                            .map(Source::Fixture);
                        }
                        let path = path.ok_or(InstallError::Stale)?;
                        package::Source::open(db.profile(), scope, store, trust, &guard)
                            .map(|source| Source::Archive(source, path))
                    })
                    .map_err(|_| UNAVAILABLE)?;
                let source = opened
                    .recv()
                    .await
                    .map_err(|_| STALE)?
                    .map_err(|error| target.problem(error))?;
                let guard = cancel.clone();
                cx.background_executor()
                    .spawn(async move { source.review(&guard).map(Finished::Reviewed) })
                    .await
                    .map_err(|error| target.problem(error))
            }
            .await;
            if !cancel.is_cancelled() {
                let _ = view.update_in(cx, |view, window, cx| {
                    view.finish_offline(target, &cancel, result, window, cx)
                });
            }
        })
        .detach();
        Ok(())
    }

    fn apply_offline(
        &mut self,
        target: Target,
        page: &Page,
        review: Review,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let client = self.profile.clone().ok_or(STALE)?;
        let prior = match &review {
            Review::Package(package) if !target.fixture => {
                package.prior().map(|s| (s, package.revoking()))
            }
            #[cfg(feature = "devtools")]
            Review::Fixture(_) if target.fixture => None,
            _ => return Err(STALE),
        };
        let revoking = prior.is_some_and(|(_, revoke)| revoke);
        if let Some((selected, revoke)) = prior {
            let stopped = self.plugin_center.update(cx, |center, cx| {
                let stopped =
                    center.retire_selection(target.scope, &page.snapshot, selected, revoke);
                if stopped {
                    cx.notify();
                }
                stopped
            });
            if !stopped {
                return Err(STALE);
            }
            self.check_workspace(window, cx);
            self.check_contributions(window, cx);
            self.check_script_panel(window, cx);
            // The old page and every other open confirmation are now stale.
            self.offline_list("正在保存选择…", window, cx);
        }
        let failed = if revoking { REVOKE_FAILED } else { UNAVAILABLE };
        let cancel = self.offline_loading(target, "正在复核并保存选择…", window, cx)?;
        // A confirmed block has already taken effect across windows. Closing
        // the dialog must not cancel the write of that decision.
        let guard = if revoking {
            CancelToken::new()
        } else {
            cancel.clone()
        };
        let work = client.submit(move |db| review.apply(db.profile(), &guard));
        cx.spawn_in(window, async move |view, cx| {
            let result = match work {
                Ok(work) => match work.recv().await {
                    Ok(Ok(message)) => Ok(Finished::Applied(message)),
                    Ok(Err(error)) if !revoking => Err(target.problem(error)),
                    _ => Err(failed),
                },
                Err(_) => Err(failed),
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

    fn offline_loading(
        &mut self,
        target: Target,
        label: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<CancelToken, &'static str> {
        let panel = self.plugins.as_mut().ok_or(STALE)?;
        let cancel = CancelToken::new();
        panel.loading = Some(Loading {
            cancel: cancel.clone(),
            scope: Some(target.scope),
            label,
        });
        panel.page.focus(Action::Close, window, cx);
        cx.notify();
        Ok(cancel)
    }

    fn finish_offline(
        &mut self,
        target: Target,
        cancel: &CancelToken,
        result: Result<Finished, &'static str>,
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
                .installer(target.scope, &panel.page.snapshot)
                .is_none()
        {
            self.offline_list(STALE, window, cx);
            return;
        }
        match result {
            Err(error) => self.offline_list(error, window, cx),
            Ok(Finished::Cancelled) => self.offline_list("已取消选择。", window, cx),
            Ok(Finished::Applied(message)) => {
                self.offline_list(message, window, cx);
                self.read_plugins(false, Some(message), window, cx);
            }
            Ok(Finished::Bundled(result)) => self.show_bundled(result, window, cx),
            Ok(Finished::Reviewed(review)) => self.show_offline(target, review, window, cx),
        }
    }

    fn show_offline(
        &mut self,
        target: Target,
        review: Review,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.plugins.as_mut() else {
            return;
        };
        let ((title, confirm), summary, destructive) = match &review {
            Review::Package(package) => (
                package.labels(),
                package.summary(),
                package.is_destructive(),
            ),
            #[cfg(feature = "devtools")]
            Review::Fixture(test) => (("审核离线测试包", "仅安装，不授权"), test.summary(), false),
        };
        panel.install = Some(Confirmation {
            target,
            review,
            summary,
            title,
            confirm,
            destructive,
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

    fn offline_list(&mut self, message: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let snapshot = self.plugin_owner().read(cx).snapshot(
            super::profile(self.mode),
            Filters::default(),
            None,
        );
        #[cfg(feature = "devtools")]
        let fixture = self.is_dev_profile(cx);
        if let Some(panel) = self.plugins.as_mut() {
            panel.install = None;
            panel.page = Page::new(
                snapshot,
                Some(Ok(message)),
                #[cfg(feature = "devtools")]
                fixture,
                cx,
            );
            panel.page.focus(Action::Refresh, window, cx);
            cx.notify();
        }
    }
}
