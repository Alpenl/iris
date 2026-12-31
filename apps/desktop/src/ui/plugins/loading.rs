//! A local discovery file is chosen by the user. Only the normal profile can
//! open its private installation store. Neither route gives authority to run.
use super::{
    Action, Desktop, Filters, Page,
    catalog::{Item, Scan, ScanRequest, discover},
    profile,
};
use crate::profile::ProfileClient;
use gpui::{Context, PathPromptOptions, Window};
use iris_app::Phase;
use iris_base::rt::CancelToken;
use iris_plugin_host::{ProfileMode, install::InstallError};

#[cfg(test)]
mod tests;

pub(super) struct Loading {
    pub(super) cancel: CancelToken,
    pub(super) scope: Option<(u64, u64)>,
    pub(super) label: &'static str,
}

impl Drop for Loading {
    fn drop(&mut self) {
        self.cancel.cancel();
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
            // An absent store has no records or revocations to inspect. Return
            // its profile scope immediately. Even an empty existing directory
            // must still go through the background worker.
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

impl Desktop {
    pub(super) fn read_plugins(
        &mut self,
        directory: bool,
        notice: Option<&'static str>,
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
                let scan = match open_store(&client, request, &cancel).await {
                    Ok(Opened::Empty(scan)) => Ok(scan),
                    Ok(Opened::Check(request)) => {
                        let guard = cancel.clone();
                        cx.background_executor()
                            .spawn(async move { request.read(&guard) })
                            .await
                            .map_err(|_| UNAVAILABLE)
                    }
                    Err(problem) => Err(problem),
                };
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
        let scope = panel.loading.take().and_then(|work| work.scope);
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
        let mut preferred = old.current().map(|item| &item.owner);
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
        let snapshot = self
            .plugin_center
            .read(cx)
            .project(mode, filters, preferred, directory);
        let focus = if snapshot.can_filter() {
            Action::Tag
        } else {
            Action::Browse
        };
        panel.page = Page::new(
            snapshot,
            message,
            #[cfg(feature = "devtools")]
            fixture,
            cx,
        );
        panel.page.focus(focus, window, cx);
        cx.notify();
    }
}
