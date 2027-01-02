//! A local discovery file is chosen by the user. Only the normal profile can
//! open its private installation store. Neither route gives authority to run.
use super::{
    Action, Desktop, Filters, Page, PluginCenter, Snapshot, Status,
    catalog::{Item, Scan, ScanRequest, discover},
    profile,
};
use crate::profile::ProfileClient;
use gpui::{Context, PathPromptOptions, Task, Window};
use iris_app::Phase;
use iris_base::rt::CancelToken;
use iris_plugin_host::{ProfileMode, install::InstallError};

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PendingOpen {
    Select(String),
    Enable(String),
    Theme(iris_plugin_host::manifest::Registration),
    PackageReview,
    Bundled(String),
    InputArchive { revision: u64, row: usize },
    Uninstall(String),
}

impl PendingOpen {
    pub(super) fn selection(&self) -> Option<&str> {
        match self {
            Self::Select(id) | Self::Enable(id) | Self::Uninstall(id) => Some(id),
            Self::Theme(owner) => Some(owner.id()),
            Self::PackageReview | Self::Bundled(_) | Self::InputArchive { .. } => None,
        }
    }
}

// The settings switch opens the same confirmation as the center. Grants to a
// viewer or source additionally need the exact selected resource or account.
pub(super) fn activation_review(
    center: &PluginCenter,
    snapshot: &Snapshot,
    target: &str,
) -> Result<Action, &'static str> {
    let item = snapshot
        .current()
        .filter(|it| it.owner.id() == target && center.current(ProfileMode::Normal, snapshot))
        .ok_or("所选插件已变化，请重新核对。")?;
    if item.can_disable() {
        return Err("此插件已启用。");
    }
    if item.status != Status::Disabled {
        return Err("当前安装记录不可启用，请核对签名审批、撤销和停用状态。");
    }
    if item.configurable {
        return Ok(Action::Preview);
    }
    if !snapshot.offers.is_empty() {
        return Ok(Action::ReviewRun);
    }
    const UNSUPPORTED: &str = "当前版本没有可以在此启用的功能。";
    let owner = item.owner.registration().ok_or(UNSUPPORTED)?;
    Err(center
        .inspect(|index, _| match index.get(owner) {
            Some(manifest)
                if manifest.source_provider.is_some()
                    && iris_plugin_host::PackageEntry::from_manifest(manifest)
                        == Ok(iris_plugin_host::PackageEntry::Script) =>
            {
                "在命令面板选择“浏览来源”，确认来源和账号后再启用。"
            }
            Some(manifest) if manifest.source_provider.is_some() => {
                "此插件为旧版 Wasm 来源包，当前版本“浏览来源”仅启用脚本来源包（如 WebDAV 0.0.14 候选包）。"
            }
            Some(_) if item.tags.has(super::catalog::Tag::Viewer) => {
                "打开文件后选择此查看器，核对本次所需的权限后再启用。"
            }
            _ => UNSUPPORTED,
        })
        .unwrap_or(UNSUPPORTED))
}

pub(super) struct Loading {
    pub(super) cancel: CancelToken,
    pub(super) scope: Option<(u64, u64)>,
    pub(super) label: &'static str,
    pub(super) pending: Option<PendingOpen>,
}

impl Drop for Loading {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

struct CancelOnDrop(CancelToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

enum Loaded {
    Store(Result<Scan, &'static str>, Option<&'static str>),
    Directory(Result<Vec<Item>, &'static str>),
}

const UNAVAILABLE: &str = "无法核验安装记录，相关插件已暂停。";
const CANCELLED: &str = "已取消选择。";

enum Opened {
    Empty(Scan),
    Check(ScanRequest),
}

async fn open_store(
    client: &ProfileClient,
    request: ScanRequest,
    cancel: &CancelToken,
) -> Result<Opened, &'static str> {
    if cancel.is_cancelled() {
        return Err(CANCELLED);
    }
    let guard = cancel.clone();
    let pending = client
        .submit(move |db| {
            if guard.is_cancelled() {
                return Err(InstallError::Stale);
            }
            let request = request.open(db.profile().root()?)?;
            Ok(match request.missing_scan() {
                Some(empty) => Opened::Empty(empty),
                None => Opened::Check(request),
            })
        })
        .map_err(|_| UNAVAILABLE)?;
    let opened = pending.recv().await.map_err(|_| UNAVAILABLE)?;
    if cancel.is_cancelled() {
        return Err(CANCELLED);
    }
    opened.map_err(|_| UNAVAILABLE)
}

async fn scan_installations(
    client: &ProfileClient,
    request: ScanRequest,
    cancel: &CancelToken,
    executor: &gpui::BackgroundExecutor,
) -> Result<Scan, &'static str> {
    match open_store(client, request, cancel).await? {
        Opened::Empty(scan) => Ok(scan),
        Opened::Check(request) => {
            let guard = cancel.clone();
            executor
                .spawn(async move { request.read(&guard) })
                .await
                .map_err(|_| UNAVAILABLE)
        }
    }
}

impl Desktop {
    /// Opening Sources also works before the plugin manager has been shown.
    /// This inspects installed releases only. No activation or plugin I/O.
    pub(in crate::ui) fn scan_source_providers(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<Task<Result<Vec<super::SourceOffer>, &'static str>>> {
        let client = self.profile.clone()?;
        let profile = (client.profile_id(), client.session_id());
        let center = self.plugin_center.read(cx);
        let request = center.scan_request(profile)?;
        let snapshot = center.snapshot(ProfileMode::Normal, super::Filters::default(), None);
        let cancel = CancelOnDrop(CancelToken::new());
        Some(cx.spawn(async move |view, cx| {
            let scan =
                scan_installations(&client, request, &cancel.0, cx.background_executor()).await?;
            view.update(cx, |view, cx| {
                if view.source_profile() != Some(profile) || view.player.phase() == Phase::Closed {
                    return Err(CANCELLED);
                }
                view.plugin_center.update(cx, |center, cx| {
                    if !center.current(ProfileMode::Normal, &snapshot) {
                        return Err(CANCELLED);
                    }
                    if center.reconcile(scan) {
                        cx.notify();
                    }
                    Ok(center.source_offers(profile))
                })
            })
            .map_err(|_| CANCELLED)?
        }))
    }

    pub(super) fn read_plugins(
        &mut self,
        directory: bool,
        notice: Option<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.read_plugins_with(directory, notice, None, window, cx);
    }

    pub(super) fn read_plugins_with(
        &mut self,
        directory: bool,
        notice: Option<&'static str>,
        pending: Option<PendingOpen>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if profile(self.mode) != ProfileMode::Normal || self.player.phase() == Phase::Closed {
            return;
        }
        let Some(panel) = self.plugins.as_mut() else {
            return;
        };
        let center = self.plugin_center.read(cx);
        if panel.loading.is_some()
            || panel.page.snapshot.examples
            || panel.page.reviewing()
            || !panel.page.snapshot.allows_local()
            || !center.current(ProfileMode::Normal, &panel.page.snapshot)
        {
            return;
        }
        let client = self.profile.clone();
        let scope = client.as_ref().map(|c| (c.profile_id(), c.session_id()));
        let request = if directory {
            None
        } else {
            scope.and_then(|s| center.scan_request(s))
        };
        if !directory && request.is_none() {
            return;
        }
        let cancel = CancelToken::new();
        panel.loading = Some(Loading {
            cancel: cancel.clone(),
            scope,
            label: if directory {
                "正在读取所选目录…"
            } else {
                "正在核验本机安装记录…"
            },
            pending,
        });
        panel.page.focus(Action::Close, window, cx);
        cx.notify();
        let picked = directory.then(|| {
            cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("查看本地 registry.json".into()),
            })
        });
        cx.spawn_in(window, async move |view, cx| {
            let loaded = if let Some(picker) = picked {
                let result = match picker.await {
                    Ok(Ok(Some(paths))) if paths.len() == 1 && !cancel.is_cancelled() => {
                        let guard = cancel.clone();
                        cx.background_executor()
                            .spawn(async move {
                                if guard.is_cancelled() {
                                    return Err(CANCELLED);
                                }
                                discover(&paths[0], ProfileMode::Normal)
                            })
                            .await
                    }
                    Ok(Ok(None)) => Err(CANCELLED),
                    _ => Err("无法选择目录文件。"),
                };
                Loaded::Directory(result)
            } else if let (Some(client), Some(request)) = (client, request) {
                let scan =
                    scan_installations(&client, request, &cancel, cx.background_executor()).await;
                Loaded::Store(scan, notice)
            } else {
                return;
            };
            if !cancel.is_cancelled() {
                let _ = view.update_in(cx, |view, window, cx| {
                    view.finish_plugin_read(&cancel, loaded, window, cx);
                });
            }
        })
        .detach();
    }

    fn finish_plugin_read(
        &mut self,
        cancel: &CancelToken,
        loaded: Loaded,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(feature = "devtools")]
        let fixture = self.is_dev_profile(cx);
        let Some(panel) = self.plugins.as_mut() else {
            return;
        };
        if !panel
            .loading
            .as_ref()
            .is_some_and(|work| work.cancel.same_token(cancel))
            || cancel.is_cancelled()
        {
            return;
        }
        let finished_work = panel.loading.take();
        let scope = finished_work.as_ref().and_then(|work| work.scope);
        let pending = finished_work.and_then(|mut work| work.pending.take());
        let mode = profile(self.mode);
        let old = &panel.page.snapshot;
        if self.player.phase() == Phase::Closed
            || mode != ProfileMode::Normal
            || scope
                != self
                    .profile
                    .as_ref()
                    .map(|c| (c.profile_id(), c.session_id()))
            || !self.plugin_center.read(cx).current(mode, old)
        {
            panel.page.focus(Action::Refresh, window, cx);
            cx.notify();
            return;
        }
        let mut directory = old.directory.clone();
        let mut filters = old.filters;
        let mut preferred = old.current().map(|item| item.owner.clone());
        let mut message = None;
        match loaded {
            Loaded::Directory(Ok(list)) => {
                directory = Some(list.into());
                filters = Filters::default();
                preferred = None;
            }
            Loaded::Directory(Err(problem)) => message = Some(Err(problem)),
            Loaded::Store(result, notice) => {
                message = notice.map(Ok);
                let scan = result.unwrap_or_else(|problem| {
                    message = Some(Err(problem));
                    Scan::default()
                });
                self.plugin_center.update(cx, |center, cx| {
                    if center.reconcile(scan) {
                        cx.notify();
                    }
                });
            }
        }
        let mut snapshot =
            self.plugin_center
                .read(cx)
                .project(mode, filters, preferred.as_ref(), directory);
        if let Some(target_id) = pending.as_ref().and_then(PendingOpen::selection)
            && let Some(idx) = snapshot
                .items
                .iter()
                .position(|item| item.owner.id() == target_id)
        {
            snapshot.selected = idx;
            snapshot.offers = self.plugin_center.read(cx).offers(&snapshot);
        }
        let default_focus = if snapshot.can_filter() {
            Action::Tag
        } else {
            Action::Browse
        };
        let focus = match &pending {
            Some(PendingOpen::Select(target_id) | PendingOpen::Enable(target_id))
                if snapshot
                    .current()
                    .is_some_and(|item| item.owner.id() == target_id) =>
            {
                Action::Select(snapshot.selected)
            }
            _ => default_focus,
        };
        let activation = if let Some(PendingOpen::Enable(id)) = &pending
            && message.is_none()
        {
            match activation_review(self.plugin_center.read(cx), &snapshot, id) {
                Ok(action) => Some(action),
                Err(reason) => {
                    message = Some(Ok(reason));
                    None
                }
            }
        } else {
            None
        };
        let next_page = Page::new(
            snapshot,
            message,
            #[cfg(feature = "devtools")]
            fixture,
            cx,
        );
        next_page.focus(focus, window, cx);
        panel.page = next_page.clone();
        if let Some(action) = activation.filter(|action| next_page.has(*action)) {
            self.plugin_action(&next_page, action, window, cx);
            return;
        }
        match pending {
            Some(PendingOpen::Theme(owner)) if message.is_none() => {
                if let Err(err) = self.preview_configuration(&next_page, Some(&owner), window, cx) {
                    self.offline_list(Err(err), window, cx);
                }
                return;
            }
            Some(PendingOpen::Bundled(id)) if message.is_none() => {
                if let Err(err) = self.inspect_selected_bundle(&next_page, id, window, cx) {
                    self.offline_list(Err(err), window, cx);
                }
                return;
            }
            Some(PendingOpen::InputArchive { revision, row }) if message.is_none() => {
                let result = self
                    .inputs
                    .archive_for_review(revision, row)
                    .map(std::path::Path::to_owned)
                    .ok_or("所选插件包已变化，请返回文件列表重新核验。")
                    .and_then(|path| self.review_input_archive(&next_page, path, window, cx));
                if let Err(err) = result {
                    self.offline_list(Err(err), window, cx);
                }
                return;
            }
            Some(PendingOpen::PackageReview)
                if message.is_none() && next_page.has(Action::ReviewPackage) =>
            {
                self.plugin_action(&next_page, Action::ReviewPackage, window, cx);
                return;
            }
            Some(PendingOpen::Uninstall(target_id))
                if message.is_none()
                    && next_page
                        .snapshot
                        .current()
                        .is_some_and(|item| item.owner.id() == target_id)
                    && next_page.has(Action::ReviewUninstall) =>
            {
                self.plugin_action(&next_page, Action::ReviewUninstall, window, cx);
                return;
            }
            _ => {}
        }
        cx.notify();
    }
}
