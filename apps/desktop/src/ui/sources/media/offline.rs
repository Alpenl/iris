//! Playback reuses the local archive grant. The user file stays untouched,
//! and the only path passed to the decoder is the verified private TS stage.
use super::{Desktop, Owner, Playing, SourceRoot, input};
use crate::ui::sources::save::offline::completion;
use futures::channel::oneshot;
use gpui::{Context, Window};
use std::sync::Arc;

impl Desktop {
    pub(in crate::ui::sources) fn play_hls_archive(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(profile) = self.source_profile() else {
            return;
        };
        let Some(root) = cx
            .try_global::<SourceRoot>()
            .and_then(|r| r.for_window(self.mode))
        else {
            self.reject_changed_source_stage(window, cx);
            return;
        };
        let Some(panel) = self.sources.as_mut().filter(|p| p.profile == Some(profile)) else {
            return;
        };
        let Some(browser) = &mut panel.archive else {
            return;
        };
        let Some(archive) = browser.package() else {
            return;
        };
        let (owner, expires) = browser.playback_scope();
        let revision = self.inputs.request();
        let (join, drained) = oneshot::channel::<()>();
        let work = cx.background_executor().spawn(async move {
            let result = input::prepare_offline(root, archive);
            (result, join)
        });
        browser.playback_work(Some(cx.spawn_in(window, async move |weak, cx| {
            let (result, join) = work.await;
            let _ = weak.update_in(cx, |host, window, cx| {
                let current = host.validate_source_panel_profile(
                    host.source_profile(),
                    Some(profile),
                    revision,
                );
                let Some(panel) = host.sources.as_mut().filter(|p| p.profile == Some(profile))
                else {
                    return;
                };
                let Some(browser) = panel
                    .archive
                    .as_mut()
                    .filter(|b| b.playback_scope().0.same_token(&owner))
                else {
                    return;
                };
                browser.playback_work(None);
                let a = host.appearance;
                let Ok(replay) = result else {
                    panel.notice = Some(a.label(
                        "无法完整校验或播放此离线包。原件保留。",
                        "Could not verify or play this entire package. The original is unchanged.",
                    ));
                    panel.mount(window, cx);
                    return;
                };
                if current.is_none() || browser.package().is_none() || replay.input.check().is_err()
                {
                    host.reject_changed_source_stage(window, cx);
                    return;
                }
                let (wake, withdrawn) = async_channel::bounded(1);
                let Ok(registration) = owner.register_callback(Arc::new(move || {
                    let _ = wake.try_send(());
                })) else {
                    return;
                };
                let Some(browser) = panel.archive.take() else {
                    return;
                };
                host.sources = None;
                host.inputs.stop();
                host.finish_progress(cx);
                let Some(request) = host.player.open(replay.input.path.clone()) else {
                    return;
                };
                let id = request.id();
                let watch = host.watch_source_expiry(id, withdrawn, expires, window, cx);
                let title = if matches!(
                    replay.summary.end,
                    iris_app::resources::hls::offline::End::Gap { .. }
                ) {
                    completion(replay.summary, a.english())
                } else {
                    a.label("HLS 离线包", "Offline HLS package").to_owned()
                };
                host.install_source_playback(
                    &request,
                    title,
                    Playing {
                        id,
                        profile,
                        input: replay.input,
                        owner: Owner::Archive(Box::new(browser)),
                        _revoke: registration,
                        _wake: watch,
                    },
                    window,
                    cx,
                );
                host.subtitles.automatic = replay.subtitle;
                host.transport_selected(&request, true, cx);
                host.start_request(request, window, cx);
            });
            drop(join);
        })));
        panel.mount(window, cx);
        self.chain_retiring(drained, cx);
    }
}
