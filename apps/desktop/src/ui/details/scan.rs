use crate::{library, profile::ProfileClient, startup::Mode, ui::Desktop};
use gpui::{Context, PathPromptOptions, Window};
use iris_app::Phase;
use iris_base::rt::CancelToken;

impl Desktop {
    pub(in crate::ui) fn library_available(&self) -> bool {
        self.mode == Mode::Normal && self.profile.is_some() && self.player.phase() != Phase::Closed
    }

    pub(in crate::ui) fn library_scanning(&self) -> bool {
        self.inputs.library_scan.is_some()
    }

    fn import_current(&self, request: u64, client: &ProfileClient) -> bool {
        self.library_available()
            && self.inputs.current(request)
            && self.profile.as_ref().is_some_and(|live| {
                live.profile_id() == client.profile_id() && live.session_id() == client.session_id()
            })
    }

    fn scanning(&self, request: u64, client: &ProfileClient, cancel: &CancelToken) -> bool {
        self.import_current(request, client)
            && self
                .inputs
                .library_scan
                .as_ref()
                .is_some_and(|scan| scan.owns(cancel))
    }

    pub(in crate::ui) fn choose_library_directory(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.library_available() || self.choosing || self.modal_open() {
            return;
        }
        if self.library_scanning() {
            self.inputs.library_scan = None;
            self.message = Some(
                self.appearance
                    .label("已请求停止扫描", "Requested a stop to the folder scan."),
            );
            cx.notify();
            return;
        }
        let Some(client) = self.profile.clone() else {
            return;
        };
        self.cancel_speed(cx);
        self.cancel_preview(cx);
        self.choosing = true;
        let request = self.inputs.request();
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(
                self.appearance
                    .label(
                        "将此文件夹的媒体加入资料库",
                        "Add media from this folder to the library",
                    )
                    .into(),
            ),
        });
        cx.spawn_in(window, async move |view, cx| {
            let picked = picked.await;
            let Ok(Some((path, cancel))) = view.update(cx, |view, cx| {
                view.choosing = false;
                cx.notify();
                if !view.import_current(request, &client) {
                    return None;
                }
                let path = match picked {
                    Ok(Ok(Some(mut paths))) if paths.len() == 1 => paths.pop()?,
                    Ok(Ok(None)) => return None,
                    _ => {
                        view.message = Some(view.appearance.label(
                            "无法选择文件夹，请重试",
                            "Could not choose a folder. Try again.",
                        ));
                        return None;
                    }
                };
                let pending = library::Request::default();
                let cancel = pending.token();
                view.inputs.library_scan = Some(pending);
                Some((path, cancel))
            }) else {
                return;
            };

            let worker = client.clone();
            let token = cancel.clone();
            let prepared = cx
                .background_executor()
                .spawn(async move { library::prepare(&worker, path, token).await })
                .await;
            if !view
                .update(cx, |view, _| view.scanning(request, &client, &cancel))
                .unwrap_or(false)
            {
                return;
            }
            let outcome = match prepared {
                Ok(scan) => {
                    let worker = client.clone();
                    cx.background_executor()
                        .spawn(async move { scan.publish_gallery(&worker).await })
                        .await
                }
                Err(error) => Err(error),
            };
            let _ = view.update_in(cx, |view, window, cx| {
                if !view.scanning(request, &client, &cancel) {
                    return;
                }
                view.inputs.library_scan = None;
                match outcome {
                    Ok(imported) => {
                        view.message = Some(if imported.batch.items().len() == 1 {
                            view.appearance.label(
                                "已更新资料库，此文件夹中没有可播放的媒体",
                                "Library updated. This folder contains no playable media.",
                            )
                        } else {
                            view.appearance.label(
                                "已更新资料库，可从图库选择媒体",
                                "Library updated. Select media in Gallery.",
                            )
                        });
                        view.accept_library(imported, window, cx);
                    }
                    Err(error) => view.message = Some(error.message(view.appearance.english())),
                }
                cx.notify();
            });
        })
        .detach();
    }
}
