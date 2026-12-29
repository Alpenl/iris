//! A WebDAV selection is never routed through local import, progress, the
//! queue or the library. Only a verified private stage reaches Playback.
mod format;
mod input;
mod playlist;
#[cfg(test)]
mod tests;

use super::{Desktop, Mode, Panel, Session, message};
use futures::{FutureExt, channel::oneshot};
use gpui::{Context, Task, Window};
pub(in crate::ui) use input::SourceRoot;
use input::{Failure, Input, Scratch, prepare, prepare_vod};
pub(in crate::ui::sources) use input::{MAX_BYTES, Progress};
use iris_app::{
    LoadId, Phase,
    resources::{
        ReadError, ReadHandle, ReadPurpose, ReadSource,
        hls::{Plan, Vod},
    },
};
use iris_base::{fs_util::new_file::PendingFile, rt::CancelCallbackRegistration};
pub(super) use playlist::{Playlist, offered};
use std::{rc::Rc, time::Instant};

pub(in crate::ui) struct Playing {
    pub(super) id: LoadId,
    profile: (u64, u64),
    input: Input,
    _session: Session,
    _revoke: CancelCallbackRegistration,
    _wake: Task<()>,
}

impl Playing {
    // Retire the permission and UI watcher immediately. The existing
    // shutdown join holds the stage until Windows releases its read handle.
    pub(in crate::ui) fn retire(self) -> PendingFile {
        self.input.grant.revoke();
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
    pub(super) fn begin_source_media(
        &mut self,
        approve_segments: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
            panel.notice = Some("当前窗口没有可用的普通资料或私有临时目录，无法点播。");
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
                    panel.notice = Some(error.message());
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
                    panel.notice = Some(message(error));
                    cx.notify();
                    return;
                }
            };
            let source = Rc::new(file.source);
            let Ok(grant) = source.grant(ReadPurpose::Open, 0..file.size, file.expires) else {
                panel.notice = Some("文件的点播授权已失效，请重新选择。");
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
            panel.notice = Some("当前窗口或所选内容已更改，点播已取消。");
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
            panel.notice = Some("原点播会话已结束，请重新选择。");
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
                    Err(error) => panel.notice = Some(error.message()),
                }
                panel.mount(window, cx);
                return;
            }
            Err(Failure::Read(ReadError::Changed)) => {
                panel.selection_changed(selection, window, cx);
                return;
            }
            Err(error) => {
                panel.notice = Some(error.message());
                panel.mount(window, cx);
                return;
            }
        };
        let Some((revoke, withdrawn)) = withdrawal(&source).ok().filter(|_| input.check().is_ok())
        else {
            panel.notice = Some("点播授权或临时文件已更改，已停止。");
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
        self.title = "WebDAV 点播 · 从“浏览 WebDAV 来源”可停止并断开".into();
        self.transport_selected(id, true, cx);
        let timeout = cx
            .background_executor()
            .timer(session.expires.saturating_duration_since(Instant::now()));
        let watch = cx.spawn_in(window, async move |weak, cx| {
            let _ = futures::future::select(Box::pin(withdrawn.recv()), timeout).await;
            let _ = weak.update_in(cx, |host, window, cx| {
                host.stop_source_media(id, "来源授权已到期或撤销，已停止点播。", window, cx);
            });
        });
        self.source_playback = Some(Playing {
            id,
            profile,
            input,
            _session: session,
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
        self.stop_source_media(id, "来源授权或临时文件已失效，已停止点播。", window, cx);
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
