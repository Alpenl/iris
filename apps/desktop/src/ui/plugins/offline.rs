//! Native package review and removal. Only an explicitly isolated dev profile
//! can enter the fixture branch. Neither file picker imports a trust root.
pub(super) mod bundled;
#[cfg(all(feature = "devtools", not(test)))]
mod installation;
#[cfg(all(feature = "devtools", test))]
pub(in crate::ui::plugins) mod installation;
mod package;
mod store;
pub(in crate::ui::plugins) use package::grouped;

use super::{
    Action, Desktop, Filters, Outcome, Page, PendingOpen, Readout, Snapshot, loading::Loading,
};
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

struct SignedRelease<'a> {
    publisher_key: &'a [u8; 32],
    manifest: &'a [u8],
    signature: &'a [u8; 64],
}

// Reviewed player build inputs only. This checkout has no approved release
// key or signed release records. Neither user files nor build environment
// variables may add to this list.
const PLAYER_RELEASES: &[SignedRelease<'static>] = &[];

pub(in crate::ui) fn restore_plugin_trust(
    profile: &iris_data::Profile,
    normal_window: bool,
) -> LocalTrust {
    let releases = if normal_window { PLAYER_RELEASES } else { &[] };
    restore_trust(profile, releases)
}

fn restore_trust(profile: &iris_data::Profile, releases: &[SignedRelease<'_>]) -> LocalTrust {
    let trust = LocalTrust::default();
    let Ok(root) = profile.root() else {
        trust.mark_revocations_unavailable();
        return trust;
    };
    // Every worker shares these denials. A corrupt profile cannot fall back
    // to a build-time approval, even on the first scan after an upgrade.
    if trust
        .restore_from_profile_dir(&root.join("plugins"))
        .is_ok()
    {
        for release in releases {
            // An invalid signature or expired decision leaves that release
            // unavailable. Unrelated releases and local playback still work.
            let _ = trust.approve_distribution(
                release.publisher_key,
                release.manifest,
                release.signature,
            );
        }
    }
    trust
}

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
            InstallError::NoRollback => "没有保留上一版本，或该版本的审批不允许回退。",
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
    Package(package::Source, package::Input),
    #[cfg(feature = "devtools")]
    Fixture(installation::Source),
}

impl Source {
    fn review(self, cancel: &CancelToken) -> store::Result<Review> {
        match self {
            Self::Package(s, input) => s
                .review(input, cancel)
                .map(|r| Review::Package(Box::new(r))),
            #[cfg(feature = "devtools")]
            Self::Fixture(s) => s.review(cancel).map(|r| Review::Fixture(Box::new(r))),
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
            Self::Package(r) => r.apply(profile, cancel),
            #[cfg(feature = "devtools")]
            Self::Fixture(r) => r.install(profile, cancel).map(|()| installation::INSTALLED),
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
    Bundled(Result<Bundled, CatalogError>, Option<String>),
    Reviewed(Review),
    Applied(&'static str, Option<String>),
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

    pub(in crate::ui) fn recheck_plugin_surfaces(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.check_workspace(window, cx);
        self.check_contributions(window, cx);
        self.check_script_panels(cx);
    }

    fn offline_context(
        &self,
        page: &Rc<Page>,
        action: Action,
        cx: &Context<Self>,
    ) -> Result<(Target, Option<InstallStore>, LocalTrust), &'static str> {
        if !self
            .plugins
            .as_ref()
            .is_some_and(|p| Rc::ptr_eq(&p.page, page) && p.loading.is_none())
        {
            return Err(STALE);
        }
        let target = self
            .offline_target(cx)
            .filter(|_| page.has(action))
            .ok_or(STALE)?;
        let (store, trust) = self
            .plugin_center
            .read(cx)
            .installer(target.scope, &page.snapshot)
            .ok_or(UNAVAILABLE)?;
        Ok((target, store, trust))
    }

    pub(super) fn review_input_archive(
        &mut self,
        page: &Rc<Page>,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let (target, store, trust) = self.offline_context(page, Action::ReviewPackage, cx)?;
        if !ordinary(target.fixture, &page.snapshot) || page.reviewing() {
            return Err(STALE);
        }
        self.pick_offline(
            target,
            store,
            trust,
            Some(package::Input::Archive(path)),
            window,
            cx,
        )
    }

    pub(super) fn inspect_selected_bundle(
        &mut self,
        page: &Rc<Page>,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let (target, _, _) = self.offline_context(page, Action::InspectBundled, cx)?;
        if !ordinary(target.fixture, &page.snapshot) || page.reviewing() {
            return Err(STALE);
        }
        self.inspect_bundled(target, Some(id), window, cx)
    }

    pub(super) fn offline_action(
        &mut self,
        page: &Rc<Page>,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let (target, store, trust) = self.offline_context(page, action, cx)?;
        let scope = target.scope;
        if action == Action::ApproveInstall {
            let pending = self
                .plugins
                .as_mut()
                .and_then(|p| p.install.take())
                .filter(|c| c.target == target)
                .ok_or(STALE)?;
            return self.apply_offline(target, page, pending.review, window, cx);
        }
        if let Action::ReviewBundled(row) = action
            && let Some(Readout::Bundled(rows)) = &page.readout
            && ordinary(target.fixture, &page.snapshot)
        {
            let package = rows
                .get(row)
                .and_then(bundled::Row::candidate)
                .ok_or(STALE)?;
            package
                .check_release(&trust)
                .map_err(|err| target.problem(err))?;
            return self.pick_offline(
                target,
                store,
                trust,
                Some(package::Input::Embedded(package)),
                window,
                cx,
            );
        }
        if page.reviewing() {
            return Err(STALE);
        }
        #[cfg(feature = "devtools")]
        if available(target.fixture, &page.snapshot) {
            return match action {
                Action::ReviewInstall => self.pick_offline(target, store, trust, None, window, cx),
                Action::RevokeInstall => {
                    let revoked = self.plugin_center.update(cx, |center, cx| {
                        let ok = center.revoke_fixture(scope, &page.snapshot);
                        if ok {
                            cx.notify();
                        }
                        ok
                    });
                    if !revoked {
                        return Err(STALE);
                    }
                    self.recheck_plugin_surfaces(window, cx);
                    self.offline_list(
                        Ok("已撤销此测试版的信任，所有窗口的相关调用已停止。"),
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
            Action::InspectBundled => return self.inspect_bundled(target, None, window, cx),
            Action::ReviewPackage => {
                return self.pick_offline(target, store, trust, None, window, cx);
            }
            Action::ReviewRollback => {
                let selected = self
                    .plugin_center
                    .read(cx)
                    .selected_release(scope, &page.snapshot)
                    .ok_or(STALE)?;
                return self.pick_offline(
                    target,
                    store,
                    trust,
                    Some(package::Input::Rollback(Box::new(selected))),
                    window,
                    cx,
                );
            }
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
                .is_none_or(|v| v.to_string() != prior.version())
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
        input: Option<package::Input>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let client = self.profile.clone().ok_or(STALE)?;
        let picker = (!target.fixture && input.is_none()).then(|| {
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
                let input = match picker {
                    Some(p) => match p.await {
                        Ok(Ok(Some(mut paths))) if paths.len() == 1 => {
                            paths.pop().map(package::Input::Archive)
                        }
                        Ok(Ok(None)) => return Ok(Finished::Cancelled),
                        _ => return Err("无法选择插件包。"),
                    },
                    None => input,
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
                        package::Source::open(db.profile(), scope, store, trust, &guard)
                            .and_then(|s| Ok(Source::Package(s, input.ok_or(InstallError::Stale)?)))
                    })
                    .map_err(|_| UNAVAILABLE)?
                    .recv()
                    .await
                    .map_err(|_| STALE)?
                    .map_err(|e| target.problem(e))?;
                let guard = cancel.clone();
                cx.background_executor()
                    .spawn(async move { opened.review(&guard).map(Finished::Reviewed) })
                    .await
                    .map_err(|e| target.problem(e))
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
            Review::Package(pkg) if !target.fixture => pkg.prior().map(|s| (s, pkg.revoking())),
            #[cfg(feature = "devtools")]
            Review::Fixture(_) if target.fixture => None,
            _ => return Err(STALE),
        };
        let revoking = prior.is_some_and(|(_, r)| r);
        let installed = match &review {
            Review::Package(pkg) => pkg.installed_id().map(str::to_owned),
            #[cfg(feature = "devtools")]
            Review::Fixture(_) => None,
        };
        if let Some((selected, revoke)) = prior {
            let stopped = self.plugin_center.update(cx, |center, cx| {
                let ok = center.retire_selection(target.scope, &page.snapshot, selected, revoke);
                if ok {
                    cx.notify();
                }
                ok
            });
            if !stopped {
                return Err(STALE);
            }
            self.recheck_plugin_surfaces(window, cx);
            // The old page and every other open confirmation are now stale.
            self.offline_list(Ok("正在保存选择…"), window, cx);
        }
        let failed = if revoking { REVOKE_FAILED } else { UNAVAILABLE };
        let cancel = self.offline_loading(target, "正在复核并保存选择…", window, cx)?;
        let guard = if revoking {
            CancelToken::new()
        } else {
            cancel.clone()
        };
        let work = client.submit(move |db| review.apply(db.profile(), &guard));
        cx.spawn_in(window, async move |view, cx| {
            let result = match work {
                Ok(w) => match w.recv().await {
                    Ok(Ok(msg)) => Ok(Finished::Applied(msg, installed)),
                    Ok(Err(e)) if !revoking => Err(target.problem(e)),
                    _ => Err(failed),
                },
                Err(_) => Err(failed),
            };
            if !cancel.is_cancelled() {
                let _ = view.update_in(cx, |v, w, cx| {
                    v.finish_offline(target, &cancel, result, w, cx)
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
            pending: None,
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
        if cancel.is_cancelled()
            || !panel
                .loading
                .as_ref()
                .is_some_and(|l| l.scope == Some(target.scope) && l.cancel.same_token(cancel))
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
            return self.offline_list(Err(STALE), window, cx);
        }
        match result {
            Err(error) => self.offline_list(Err(error), window, cx),
            Ok(Finished::Cancelled) => self.offline_list(Ok("已取消选择。"), window, cx),
            Ok(Finished::Applied(msg, installed)) => {
                self.offline_list(Ok(msg), window, cx);
                self.read_plugins_with(
                    false,
                    Some(msg),
                    installed.map(PendingOpen::Select),
                    window,
                    cx,
                );
            }
            Ok(Finished::Bundled(res, selected)) => {
                self.show_bundled(res, selected.as_deref(), window, cx)
            }
            Ok(Finished::Reviewed(rev)) => self.show_offline(target, rev, window, cx),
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
            Review::Package(p) => (p.labels(), p.summary(), p.is_destructive()),
            #[cfg(feature = "devtools")]
            Review::Fixture(t) => (("审核离线测试包", "仅安装，不授权"), t.summary(), false),
        };
        panel.install = Some(Confirmation {
            target,
            review,
            summary,
            title,
            confirm,
            destructive,
        });
        panel.page = Page::with_handles(
            panel.page.snapshot.clone(),
            None,
            None,
            None,
            vec![Action::Refresh, Action::Close, Action::ApproveInstall],
            cx,
        );
        panel.page.focus(Action::Refresh, window, cx);
        cx.notify();
    }

    pub(super) fn offline_list(
        &mut self,
        message: Outcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
                Some(message),
                #[cfg(feature = "devtools")]
                fixture,
                cx,
            );
            panel.page.focus(Action::Refresh, window, cx);
            cx.notify();
        }
    }
}
