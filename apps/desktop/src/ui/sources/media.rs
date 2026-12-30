//! A WebDAV selection is never routed through local import, progress, the
//! queue or the library. Only a verified private stage reaches Playback.
mod format;
mod input;
mod playlist;
#[cfg(test)]
mod tests;

use super::{Desktop, Mode, Panel, Session, http_url, message};
use futures::{FutureExt, channel::oneshot};
use gpui::{Context, Task, Window};
pub(in crate::ui) use input::SourceRoot;
pub(super) use input::{Failure, Input, MAX_BYTES, Progress, prepare as prepare_direct};
use input::{Scratch, prepare, prepare_vod};
use iris_app::{
    LoadId, OpenRequest, Phase,
    resources::{
        ReadError, ReadHandle, ReadPurpose, ReadSource,
        hls::{Plan, Vod},
    },
    resume::MediaKey,
};
use iris_base::{
    fs_util::new_file::PendingFile,
    rt::{CancelCallbackRegistration, CancelToken},
};
pub(super) use playlist::{Playlist, offered};
use std::{rc::Rc, time::Instant};

enum Owner {
    Session(Box<Session>),
    Token(CancelToken),
}

enum DirectOutcome {
    Ready(Box<Input>, http_url::DirectMedia),
    NeedsApproval(Box<http_url::DirectReview>),
    DirectErr(http_url::DirectError),
    Fail(Failure),
}

impl Owner {
    fn revoke(self) {
        match self {
            Self::Session(session) => drop(session),
            Self::Token(token) => {
                token.cancel();
            }
        }
    }
}

pub(in crate::ui) struct Playing {
    pub(super) id: LoadId,
    profile: (u64, u64),
    input: Input,
    owner: Owner,
    _revoke: CancelCallbackRegistration,
    _wake: Task<()>,
}

impl Playing {
    // Retire the permission and UI watcher immediately. The existing
    // shutdown join holds the stage until Windows releases its read handle.
    pub(in crate::ui) fn retire(self) -> PendingFile {
        self.input.grant.revoke();
        self.owner.revoke();
        self.input.stage
    }
}

fn withdrawal(
    source: &ReadSource,
) -> Result<(CancelCallbackRegistration, async_channel::Receiver<()>), ReadError> {
    let (wake, withdrawn) = async_channel::bounded(1);
    let registration = source.on_revoke(move || {
        let _ = wake.try_send(());
    })?;
    Ok((registration, withdrawn))
}

enum Job {
    File(ReadHandle),
    Manifest(ReadHandle),
    Segments(Box<Vod>),
}

enum Prepared {
    Input(Box<Input>),
    Manifest(Plan),
}

impl Job {
    fn run(self, root: Scratch) -> Result<Prepared, Failure> {
        let input = match self {
            Self::File(file) => prepare(root, file)?,
            Self::Manifest(file) => {
                return Plan::open(file)
                    .map(Prepared::Manifest)
                    .map_err(Failure::hls);
            }
            Self::Segments(vod) => prepare_vod(root, vod)?,
        };
        Ok(Prepared::Input(Box::new(input)))
    }
}

impl Panel {
    pub(super) fn cancel_reading(&mut self) {
        self.media_progress = None;
        self.playlist = None;
        if let Some(source) = self.reading.take() {
            source.revoke_all();
            self.loading = None;
        }
    }
}

impl Desktop {
    pub(super) fn begin_direct_media(
        &mut self,
        review: http_url::DirectReview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let a = self.appearance;
        let profile = self.source_profile();
        let Some(panel) = &mut self.sources else {
            return;
        };
        let Some(root) = cx
            .try_global::<SourceRoot>()
            .and_then(|root| root.for_window(self.mode))
            .filter(|_| profile.is_some() && profile == panel.profile)
        else {
            panel.notice = Some(a.label(
                "当前窗口没有可用的普通资料或私有临时目录，无法点播。",
                "No normal profile or private temp directory is available for playback.",
            ));
            panel.mount(window, cx);
            return;
        };
        let cancel = CancelToken::new();
        let probe_cancel = cancel.clone();
        let profile_id = profile.map_or(0, |p| p.0);
        let revision = self.inputs.request();
        let (owner, drained) = oneshot::channel::<()>();
        let (root, updates) = root.monitored();
        let work = cx.background_executor().spawn(async move {
            let outcome = match http_url::probe(review, profile_id, probe_cancel) {
                Ok(http_url::ProbeOutcome::NeedsApproval(next)) => {
                    DirectOutcome::NeedsApproval(Box::new(next))
                }
                Ok(http_url::ProbeOutcome::Ready(media)) => match media.grant() {
                    Ok(grant) => match prepare(root, grant) {
                        Ok(input) => DirectOutcome::Ready(Box::new(input), media),
                        Err(fail) => DirectOutcome::Fail(fail),
                    },
                    Err(err) => DirectOutcome::Fail(Failure::from(err)),
                },
                Err(direct) => DirectOutcome::DirectErr(direct),
            };
            (outcome, owner)
        });
        let earlier = self.retiring.take();
        self.retiring = Some(
            cx.spawn(async move |_, _| {
                let _ = drained.await;
                if let Some(task) = earlier {
                    task.await?;
                }
                Ok(())
            })
            .shared(),
        );
        panel.media_progress = None;
        panel.direct_cancel = Some(cancel.clone());
        panel.loading = Some(cx.spawn_in(window, async move |weak, cx| {
            while let Ok(progress) = updates.recv().await {
                let current = weak.update_in(cx, |host, _, cx| {
                    if host.source_profile() != profile || !host.inputs.current(revision) {
                        return false;
                    }
                    let Some(panel) = &mut host.sources else {
                        return false;
                    };
                    if panel.profile != profile
                        || !panel
                            .direct_cancel
                            .as_ref()
                            .is_some_and(|c| c.same_token(&cancel))
                    {
                        return false;
                    }
                    panel.media_progress = Some(progress);
                    cx.notify();
                    true
                });
                if !matches!(current, Ok(true)) {
                    cancel.cancel();
                    break;
                }
            }
            let (result, owner) = work.await;
            let _ = weak.update_in(cx, |host, window, cx| {
                host.finish_direct_media(cancel, revision, result, window, cx);
            });
            drop(owner);
        }));
        panel.mount(window, cx);
    }

    fn finish_direct_media(
        &mut self,
        cancel: CancelToken,
        revision: u64,
        result: DirectOutcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let a = self.appearance;
        let profile = self.source_profile();
        let Some(panel) = &mut self.sources else {
            return;
        };
        if !panel
            .direct_cancel
            .as_ref()
            .is_some_and(|active| active.same_token(&cancel))
        {
            return;
        }
        panel.direct_cancel = None;
        panel.media_progress = None;
        panel.loading = None;
        let Some(profile) = profile.filter(|p| {
            self.mode == Mode::Normal
                && Some(*p) == panel.profile
                && self.inputs.current(revision)
                && self.player.phase() != Phase::Closed
        }) else {
            cancel.cancel();
            panel.disconnect();
            panel.notice = Some(a.label(
                "当前窗口或所选内容已更改，点播已取消。",
                "Window or selection changed; playback cancelled.",
            ));
            panel.mount(window, cx);
            return;
        };
        let (input, media) = match result {
            DirectOutcome::Ready(input, media) => (*input, media),
            DirectOutcome::NeedsApproval(next_review) => {
                panel.direct_review = Some(*next_review);
                panel.notice = Some(a.label(
                    "目标重定向到新来源，凭据已清除。请核对规范来源与路径后再次确认。",
                    "Redirected to a new origin (credentials stripped). Review and approve the target origin and path.",
                ));
                panel.mount(window, cx);
                return;
            }
            DirectOutcome::DirectErr(direct) => {
                panel.notice = Some(direct.message(a.english()));
                panel.mount(window, cx);
                return;
            }
            DirectOutcome::Fail(fail) => {
                panel.notice = Some(fail.message(a.english()));
                panel.mount(window, cx);
                return;
            }
        };
        let Some((revoke, withdrawn)) = withdrawal(&media.source)
            .ok()
            .filter(|_| input.check().is_ok())
        else {
            cancel.cancel();
            panel.notice = Some(a.label(
                "点播授权或临时文件已更改，已停止。",
                "Playback authorization or temporary file changed. Stopped.",
            ));
            panel.mount(window, cx);
            return;
        };
        self.sources = None;
        self.inputs.stop();
        self.finish_progress(cx);
        let Some(request) = self.player.open(input.path.clone()) else {
            return;
        };
        let id = request.id();
        self.prepare_request(&request, false, window, cx);
        self.details.clear();
        self.title = format!(
            "{} · {}",
            media.title,
            a.label("直链点播", "Direct URL playback")
        );
        self.transport_selected(id, true, cx);
        let timeout = cx
            .background_executor()
            .timer(media.expires.saturating_duration_since(Instant::now()));
        let watch = cx.spawn_in(window, async move |weak, cx| {
            let _ = futures::future::select(Box::pin(withdrawn.recv()), timeout).await;
            let _ = weak.update_in(cx, |host, window, cx| {
                let status = host.appearance.label(
                    "来源授权已到期或撤销，已停止点播。",
                    "Source authorization expired or was revoked. Playback stopped.",
                );
                host.stop_source_media(id, status, window, cx);
            });
        });
        self.source_playback = Some(Playing {
            id,
            profile,
            input,
            owner: Owner::Token(media.cancel),
            _revoke: revoke,
            _wake: watch,
        });
        self.start_request(request, window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn start_queued_remote(
        &mut self,
        request: OpenRequest,
        key: MediaKey,
        profile: (u64, u64),
        input: Input,
        source: Rc<ReadSource>,
        expires: Instant,
        title: String,
        explicit_user: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let a = self.appearance;
        let id = request.id();
        let Some((revoke, withdrawn)) = withdrawal(&source).ok().filter(|_| input.check().is_ok())
        else {
            self.failed(id, window, cx);
            return;
        };
        self.inputs.clear_pending_resolution();
        self.prepare_request(&request, false, window, cx);
        self.details.clear();
        self.title = format!("{} · {}", title, a.label("来源点播", "Source playback"));
        self.transport_selected(id, explicit_user, cx);
        let timeout = cx
            .background_executor()
            .timer(expires.saturating_duration_since(Instant::now()));
        let watch = cx.spawn_in(window, async move |weak, cx| {
            let _ = futures::future::select(Box::pin(withdrawn.recv()), timeout).await;
            let _ = weak.update_in(cx, |host, window, cx| {
                let status = host.appearance.label(
                    "来源授权已到期或撤销，已停止点播。",
                    "Source authorization expired or was revoked. Playback stopped.",
                );
                host.stop_source_media(id, status, window, cx);
            });
        });
        self.source_playback = Some(Playing {
            id,
            profile,
            input,
            owner: Owner::Token(CancelToken::new()),
            _revoke: revoke,
            _wake: watch,
        });
        self.begin_progress(request, Some(key), explicit_user, window, cx);
    }

    pub(super) fn begin_source_media(
        &mut self,
        approve_segments: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let a = self.appearance;
        let profile = self.source_profile();
        let Some(panel) = &mut self.sources else {
            return;
        };
        let (Some(session), Some(index)) = (&mut panel.session, panel.selected) else {
            return;
        };
        let Some(root) = cx
            .try_global::<SourceRoot>()
            .and_then(|root| root.for_window(self.mode))
            .filter(|_| profile.is_some() && profile == panel.profile)
        else {
            panel.notice = Some(a.label(
                "当前窗口没有可用的普通资料或私有临时目录，无法点播。",
                "No normal profile or private temp directory is available for playback.",
            ));
            cx.notify();
            return;
        };
        let (source, job) = if approve_segments {
            let (Some(playlist), Some(source)) = (panel.playlist.take(), panel.reading.clone())
            else {
                return;
            };
            let result = if self.inputs.current(playlist.revision) {
                playlist.approve(session, index, &source)
            } else {
                Err(Failure::Read(ReadError::Revoked))
            };
            match result {
                Ok(vod) => (source, Job::Segments(Box::new(vod))),
                Err(error) => {
                    panel.cancel_reading();
                    panel.notice = Some(error.message(a.english()));
                    panel.mount(window, cx);
                    return;
                }
            }
        } else {
            if panel.reading.is_some() || !offered(session, index) {
                return;
            }
            let file = match session.open(index) {
                Ok(file) => file,
                Err(error) => {
                    panel.notice = Some(message(error, a.english()));
                    cx.notify();
                    return;
                }
            };
            let source = Rc::new(file.source);
            let Ok(grant) = source.grant(ReadPurpose::Open, 0..file.size, file.expires) else {
                panel.notice = Some(a.label(
                    "文件的点播授权已失效，请重新选择。",
                    "File playback authorization expired. Select it again.",
                ));
                cx.notify();
                return;
            };
            let job = if playlist::manifest(session, index) {
                Job::Manifest(grant)
            } else {
                Job::File(grant)
            };
            (source, job)
        };
        let selection = session.selection_key(index);
        let revision = self.inputs.request();
        // Cancelling a foreground task cannot interrupt a blocking read in
        // its last poll. Join the stage owner before removing the session
        // directory even if its window and result receiver have gone away.
        let (owner, drained) = oneshot::channel::<()>();
        let (root, updates) = root.monitored();
        let work = cx
            .background_executor()
            .spawn(async move { (job.run(root), owner) });
        let earlier = self.retiring.take();
        self.retiring = Some(
            cx.spawn(async move |_, _| {
                let _ = drained.await;
                if let Some(task) = earlier {
                    task.await?;
                }
                Ok(())
            })
            .shared(),
        );
        panel.media_progress = None;
        panel.reading = Some(source.clone());
        panel.loading = Some(cx.spawn_in(window, async move |weak, cx| {
            while let Ok(progress) = updates.recv().await {
                let current = weak.update_in(cx, |host, _, cx| {
                    if host.source_profile() != profile || !host.inputs.current(revision) {
                        return false;
                    }
                    let Some(panel) = &mut host.sources else {
                        return false;
                    };
                    if panel.profile != profile
                        || !panel
                            .reading
                            .as_ref()
                            .is_some_and(|r| Rc::ptr_eq(r, &source))
                    {
                        return false;
                    }
                    panel.media_progress = Some(progress);
                    cx.notify();
                    true
                });
                if !matches!(current, Ok(true)) {
                    source.revoke_all();
                    break;
                }
            }
            let (result, owner) = work.await;
            let _ = weak.update_in(cx, |host, window, cx| {
                host.finish_source_media(source, revision, selection, result, window, cx);
            });
            drop(owner);
        }));
        panel.mount(window, cx);
    }

    fn finish_source_media(
        &mut self,
        source: Rc<ReadSource>,
        revision: u64,
        selection: super::session::SelectionKey,
        result: Result<Prepared, Failure>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let a = self.appearance;
        let profile = self.source_profile();
        let Some(panel) = &mut self.sources else {
            return;
        };
        if !panel
            .reading
            .as_ref()
            .is_some_and(|active| Rc::ptr_eq(active, &source))
        {
            return;
        }
        panel.reading = None;
        panel.media_progress = None;
        panel.loading = None;
        let Some(profile) = profile.filter(|p| {
            self.mode == Mode::Normal
                && Some(*p) == panel.profile
                && self.inputs.current(revision)
                && self.player.phase() != Phase::Closed
        }) else {
            panel.disconnect();
            panel.notice = Some(a.label(
                "当前窗口或所选内容已更改，点播已取消。",
                "Window or selection changed; playback cancelled.",
            ));
            panel.mount(window, cx);
            return;
        };
        if !selection.current(panel.session.as_ref(), panel.selected) {
            source.revoke_all();
            let _ = panel.rebuild(cx);
            cx.notify();
            return;
        }
        let Some(session) = panel.session.as_ref() else {
            return;
        };
        let identity = source.identity();
        if identity.profile != profile.0 || identity.source != session.id() {
            panel.disconnect();
            panel.notice = Some(a.label(
                "原点播会话已结束，请重新选择。",
                "Original playback session ended. Select again.",
            ));
            panel.mount(window, cx);
            return;
        }
        let input = match result {
            Ok(Prepared::Input(input)) => *input,
            Ok(Prepared::Manifest(plan)) => {
                let Some(row) = panel.selected else {
                    return;
                };
                match Playlist::review(session, row, plan, revision) {
                    Ok(playlist) => {
                        panel.playlist = Some(playlist);
                        panel.reading = Some(source);
                    }
                    Err(error) => panel.notice = Some(error.message(a.english())),
                }
                panel.mount(window, cx);
                return;
            }
            Err(Failure::Read(ReadError::Changed)) => {
                panel.selection_changed(selection, window, cx);
                return;
            }
            Err(error) => {
                panel.notice = Some(error.message(a.english()));
                panel.mount(window, cx);
                return;
            }
        };
        let Some((revoke, withdrawn)) = withdrawal(&source).ok().filter(|_| input.check().is_ok())
        else {
            panel.notice = Some(a.label(
                "点播授权或临时文件已更改，已停止。",
                "Playback authorization or temporary file changed. Stopped.",
            ));
            panel.mount(window, cx);
            return;
        };
        let Some(session) = panel.session.take() else {
            return;
        };
        self.sources = None;
        self.inputs.stop();
        self.finish_progress(cx);
        let Some(request) = self.player.open(input.path.clone()) else {
            return;
        };
        let id = request.id();
        self.prepare_request(&request, false, window, cx);
        // Local imports may authorize photo operations and sidecars. This
        // one-use input grants neither. Keep locators out of the window title.
        self.details.clear();
        self.title = a
            .label(
                "WebDAV 点播 · 从“浏览 WebDAV 来源”可停止并断开",
                "WebDAV playback · Stop & disconnect from Browse WebDAV Sources",
            )
            .into();
        self.transport_selected(id, true, cx);
        let timeout = cx
            .background_executor()
            .timer(session.expires.saturating_duration_since(Instant::now()));
        let watch = cx.spawn_in(window, async move |weak, cx| {
            let _ = futures::future::select(Box::pin(withdrawn.recv()), timeout).await;
            let _ = weak.update_in(cx, |host, window, cx| {
                let status = host.appearance.label(
                    "来源授权已到期或撤销，已停止点播。",
                    "Source authorization expired or was revoked. Playback stopped.",
                );
                host.stop_source_media(id, status, window, cx);
            });
        });
        self.source_playback = Some(Playing {
            id,
            profile,
            input,
            owner: Owner::Session(Box::new(session)),
            _revoke: revoke,
            _wake: watch,
        });
        self.start_request(request, window, cx);
    }

    /// Before a delayed attach and before each delivery, including frames
    /// already queued when the withdrawal was posted.
    pub(in crate::ui) fn source_delivery(
        &mut self,
        id: LoadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(active) = &self.source_playback else {
            return true;
        };
        if active.id != id || !self.player.is_current(id) {
            return false;
        }
        if self.mode == Mode::Normal
            && self.source_profile() == Some(active.profile)
            && active.input.grant.check().is_ok()
            && (self.media.is_some() || active.input.check().is_ok())
        {
            return true;
        }
        let status = self.appearance.label(
            "来源授权或临时文件已失效，已停止点播。",
            "Source authorization or temporary file expired. Playback stopped.",
        );
        self.stop_source_media(id, status, window, cx);
        false
    }

    pub(super) fn stop_source_media(
        &mut self,
        id: LoadId,
        status: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .source_playback
            .as_ref()
            .is_none_or(|active| active.id != id)
            || !self.player.failed(id)
        {
            return;
        }
        // Invalidate the generation first, without reporting a user stop as
        // a decoder failure. Never let a late timeout stop a replacement load.
        self.transport_retired(id, cx);
        self.retire(cx);
        self.audio_controls.dismiss(window, cx);
        self.jump = None;
        self.video.clear(window);
        self.title.clear();
        self.message = Some(status);
        self.placement_media(window, cx);
        if let Some(panel) = &mut self.sources
            && panel.playing == Some(id)
        {
            panel.playing = None;
            panel.notice = Some(status);
            panel.mount(window, cx);
        } else if !self.modal_open() && !self.gallery.focused(window) {
            window.focus(&self.open_focus, cx);
        }
        cx.notify();
    }
}
