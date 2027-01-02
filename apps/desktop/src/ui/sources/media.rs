//! A WebDAV selection is never routed through local import, progress, the
//! queue or the library. Only a verified private stage reaches Playback.
mod format;
mod input;
#[cfg(feature = "devtools")]
mod offline;
mod playlist;
mod split;
pub(super) use split::Split;
#[cfg(test)]
mod tests;

use super::{Desktop, Mode, Panel, Session, http_url, message};
use futures::{FutureExt, channel::oneshot};
use gpui::{Context, Task, Window};
pub(in crate::ui) use input::SourceRoot;
#[cfg(test)]
pub(super) use input::prepare_photo;
pub(super) use input::{Failure, Input, MAX_BYTES, Progress, prepare as prepare_direct};
use input::{Scratch, prepare, prepare_segments};
use iris_app::{
    LoadId, OpenRequest, Phase,
    resources::{
        ReadError, ReadHandle, ReadPurpose, ReadSource,
        hls::{Plan, Segments, SplitTracks},
    },
    resume::MediaKey,
};
use iris_base::rt::{CancelCallbackRegistration, CancelToken};
#[cfg(feature = "devtools")]
pub(super) use playlist::advance_recording;
pub(super) use playlist::{Playlist, manifest as is_manifest, offered};
use std::{rc::Rc, time::Instant};

enum Owner {
    #[cfg(feature = "devtools")]
    Archive(Box<super::archive::Browser>),
    Session(Box<Session>),
    Token(CancelToken),
    Photo(crate::library::Request),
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
            #[cfg(feature = "devtools")]
            Self::Archive(browser) => drop(browser),
            Self::Session(session) => drop(session),
            Self::Photo(request) => drop(request),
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
    pub(in crate::ui) fn live(&self) -> bool {
        matches!(self.input.grant, input::Grant::Hls { live: Some(_), .. })
    }

    pub(in crate::ui) fn kind(&self) -> iris_media::PlaybackInput {
        match &self.input.grant {
            input::Grant::Photo(_) => iris_media::PlaybackInput::Photo,
            input::Grant::Split(pair) => iris_media::PlaybackInput::Split(pair.audio.clone()),
            input::Grant::Hls {
                live: Some((stream, _)),
                ..
            } => iris_media::PlaybackInput::Live(stream.clone()),
            _ => iris_media::PlaybackInput::File,
        }
    }
    // Retire the permission and UI watcher immediately. The existing
    // shutdown join holds the stage until Windows releases its read handle.
    pub(in crate::ui) fn retire(self) -> impl Send + use<> {
        self.input.grant.revoke();
        self.owner.revoke();
        self.input
    }
}

type Withdrawal = (CancelCallbackRegistration, async_channel::Receiver<()>);

fn withdrawal(source: &ReadSource) -> Result<Withdrawal, ReadError> {
    let (wake, withdrawn) = async_channel::bounded(1);
    let registration = source.on_revoke(move || {
        let _ = wake.try_send(());
    })?;
    Ok((registration, withdrawn))
}

/// Reserve the revocation listener while the original player is still
/// intact. A failed registration or replaced stage must not advance it.
pub(super) fn queued_withdrawal(source: &ReadSource, input: &Input) -> Option<Withdrawal> {
    if !matches!(&input.grant, input::Grant::Single(file) if file.identity() == source.identity()) {
        return None;
    }
    let watch = withdrawal(source).ok()?;
    input.check().ok()?;
    Some(watch)
}

enum Job {
    File(ReadHandle),
    Manifest(ReadHandle),
    Segments(Box<Segments>),
    Split(Box<SplitTracks>, String, String),
}

enum Prepared {
    Input(Box<Input>),
    Manifest(Box<Plan>),
}

impl Job {
    fn run(self, root: Scratch) -> Result<Prepared, Failure> {
        let input = match self {
            Self::File(file) => prepare(root, file)?,
            Self::Manifest(file) => {
                return Plan::open(file)
                    .map(Box::new)
                    .map(Prepared::Manifest)
                    .map_err(Failure::hls);
            }
            Self::Segments(group) => prepare_segments(root, group)?,
            Self::Split(tracks, video, audio) => input::prepare_split(root, *tracks, video, audio)?,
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

pub(super) struct QueuedRemote {
    pub request: OpenRequest,
    pub key: MediaKey,
    pub profile: (u64, u64),
    pub input: Input,
    pub withdrawal: Withdrawal,
    pub expires: Instant,
    pub title: String,
    pub explicit_user: bool,
}

struct SourceJob<R> {
    profile: Option<(u64, u64)>,
    revision: u64,
    updates: async_channel::Receiver<Progress>,
    work: Task<(R, oneshot::Sender<()>)>,
    drained: oneshot::Receiver<()>,
}

impl Desktop {
    fn chain_retiring(&mut self, drained: oneshot::Receiver<()>, cx: &Context<Self>) {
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
    }

    fn watch_source_expiry(
        &self,
        id: LoadId,
        withdrawn: async_channel::Receiver<()>,
        expires: Instant,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> Task<()> {
        let timeout = cx
            .background_executor()
            .timer(expires.saturating_duration_since(Instant::now()));
        cx.spawn_in(window, async move |weak, cx| {
            let _ = futures::future::select(Box::pin(withdrawn.recv()), timeout).await;
            let _ = weak.update_in(cx, |host, window, cx| {
                let status = host.appearance.label(
                    "来源授权已到期或撤销，已停止点播。",
                    "Source authorization expired or was revoked. Playback stopped.",
                );
                host.stop_source_media(id, status, window, cx);
            });
        })
    }

    fn source_root_for(
        &self,
        profile: Option<(u64, u64)>,
        panel_profile: Option<(u64, u64)>,
        cx: &Context<Self>,
    ) -> Option<Scratch> {
        cx.try_global::<SourceRoot>()
            .and_then(|root| root.for_window(self.mode))
            .filter(|_| profile.is_some() && profile == panel_profile)
    }

    fn spawn_source_job<R: Send + 'static>(
        &mut self,
        job: SourceJob<R>,
        is_current: impl Fn(&Panel) -> bool + 'static,
        on_cancel: impl FnOnce() + 'static,
        on_finish: impl FnOnce(&mut Self, R, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let SourceJob {
            profile,
            revision,
            updates,
            work,
            drained,
        } = job;
        if let Some(panel) = &mut self.sources {
            panel.media_progress = None;
            panel.loading = Some(cx.spawn_in(window, async move |weak, cx| {
                while let Ok(progress) = updates.recv().await {
                    let current = weak.update_in(cx, |host, _, cx| {
                        let valid =
                            host.source_profile() == profile && host.inputs.current(revision);
                        let Some(panel) = host
                            .sources
                            .as_mut()
                            .filter(|p| valid && p.profile == profile && is_current(p))
                        else {
                            return false;
                        };
                        panel.media_progress = Some(progress);
                        cx.notify();
                        true
                    });
                    if !matches!(current, Ok(true)) {
                        on_cancel();
                        break;
                    }
                }
                let (result, owner) = work.await;
                let _ = weak.update_in(cx, |host, window, cx| on_finish(host, result, window, cx));
                drop(owner);
            }));
            panel.mount(window, cx);
        }
        self.chain_retiring(drained, cx);
    }

    fn validate_source_panel_profile(
        &self,
        profile: Option<(u64, u64)>,
        panel_profile: Option<(u64, u64)>,
        revision: u64,
    ) -> Option<(u64, u64)> {
        profile.filter(|p| {
            self.mode == Mode::Normal
                && Some(*p) == panel_profile
                && self.inputs.current(revision)
                && self.player.phase() != Phase::Closed
        })
    }

    fn disconnect_changed_source_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let a = self.appearance;
        if let Some(panel) = &mut self.sources {
            panel.disconnect_with_ui(cx);
            panel.notice = Some(a.label(
                "当前窗口或所选内容已更改，点播已取消。",
                "Window or selection changed; playback cancelled.",
            ));
            panel.mount(window, cx);
        }
    }

    fn reject_changed_source_stage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let a = self.appearance;
        if let Some(panel) = &mut self.sources {
            panel.notice = Some(a.label(
                "点播授权或临时文件已更改，已停止。",
                "Playback authorization or temporary file changed. Stopped.",
            ));
            panel.mount(window, cx);
        }
    }

    fn install_source_playback(
        &mut self,
        request: &OpenRequest,
        title: String,
        playing: Playing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prepare_request(request, false, window, cx);
        self.details.clear();
        self.title = title;
        self.source_playback = Some(playing);
    }

    pub(super) fn begin_direct_media(
        &mut self,
        review: http_url::DirectReview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let a = self.appearance;
        let profile = self.source_profile();
        let Some(panel_profile) = self.sources.as_ref().map(|p| p.profile) else {
            return;
        };
        let Some(root) = self.source_root_for(profile, panel_profile, cx) else {
            if let Some(panel) = &mut self.sources {
                panel.notice = Some(a.label(
                    "当前窗口没有可用的普通资料或私有临时目录，无法点播。",
                    "No normal profile or private temp directory is available for playback.",
                ));
                panel.mount(window, cx);
            }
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
        if let Some(panel) = &mut self.sources {
            panel.direct_cancel = Some(cancel.clone());
        }
        let check_cancel = cancel.clone();
        let stop_cancel = cancel.clone();
        self.spawn_source_job(
            SourceJob {
                profile,
                revision,
                updates,
                work,
                drained,
            },
            move |p| {
                p.direct_cancel
                    .as_ref()
                    .is_some_and(|c| c.same_token(&check_cancel))
            },
            move || {
                stop_cancel.cancel();
            },
            move |host, result, window, cx| {
                host.finish_direct_media(cancel, revision, result, window, cx);
            },
            window,
            cx,
        );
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
        let panel_profile = {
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
            panel.profile
        };
        let Some(profile) = self.validate_source_panel_profile(profile, panel_profile, revision)
        else {
            cancel.cancel();
            self.disconnect_changed_source_panel(window, cx);
            return;
        };
        let Some(panel) = &mut self.sources else {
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
            DirectOutcome::DirectErr(d) => {
                panel.notice = Some(d.message(a.english()));
                panel.mount(window, cx);
                return;
            }
            DirectOutcome::Fail(f) => {
                panel.notice = Some(f.message(a.english()));
                panel.mount(window, cx);
                return;
            }
        };
        let Some((revoke, withdrawn)) = withdrawal(&media.source)
            .ok()
            .filter(|_| input.check().is_ok())
        else {
            cancel.cancel();
            self.reject_changed_source_stage(window, cx);
            return;
        };
        self.sources = None;
        self.inputs.stop();
        self.finish_progress(cx);
        let Some(request) = self.player.open(input.path.clone()) else {
            return;
        };
        let id = request.id();
        let watch = self.watch_source_expiry(id, withdrawn, media.expires, window, cx);
        let title = format!(
            "{} · {}",
            media.title,
            a.label("直链点播", "Direct URL playback")
        );
        self.install_source_playback(
            &request,
            title,
            Playing {
                id,
                profile,
                input,
                owner: Owner::Token(media.cancel),
                _revoke: revoke,
                _wake: watch,
            },
            window,
            cx,
        );
        self.transport_selected(&request, true, cx);
        self.start_request(request, window, cx);
    }

    pub(super) fn start_queued_remote(
        &mut self,
        queued: QueuedRemote,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let QueuedRemote {
            request,
            key,
            profile,
            input,
            withdrawal: (revoke, withdrawn),
            expires,
            title,
            explicit_user,
        } = queued;
        let a = self.appearance;
        let id = request.id();
        self.inputs.clear_pending_resolution();
        let watch = self.watch_source_expiry(id, withdrawn, expires, window, cx);
        let full_title = format!("{} · {}", title, a.label("来源点播", "Source playback"));
        self.install_source_playback(
            &request,
            full_title,
            Playing {
                id,
                profile,
                input,
                owner: Owner::Token(CancelToken::new()),
                _revoke: revoke,
                _wake: watch,
            },
            window,
            cx,
        );
        self.transport_selected(&request, explicit_user, cx);
        self.begin_progress(request, Some((key, None)), explicit_user, window, cx);
    }

    pub(in crate::ui) fn open_album_photo(
        &mut self,
        slot: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(profile) = self.source_profile() else {
            return;
        };
        let Some(album) = self
            .gallery
            .album
            .as_ref()
            .filter(|a| a.current(Some(profile)))
        else {
            return;
        };
        let Some(file) = album.photo(slot) else {
            return;
        };
        let Some(root) = cx
            .try_global::<SourceRoot>()
            .and_then(|s| s.for_window(self.mode))
        else {
            return;
        };
        let Ok(grant) = album.grant(slot) else { return };
        let rev = self.inputs.request();
        let pending = crate::library::Request::default();
        let token = pending.token();
        if grant.cancel_with(&token).is_err() {
            return;
        }
        self.inputs.resolving = Some(pending);
        let (owner, drained) = oneshot::channel::<()>();
        let work = cx
            .background_executor()
            .spawn(async move { (input::prepare_photo(root, grant), owner) });
        self.chain_retiring(drained, cx);
        cx.spawn_in(window, async move |weak, cx| {
            let (result, owner) = work.await;
            let _ = weak.update_in(cx, |view, window, cx| {
                if !view
                    .inputs
                    .resolving
                    .as_ref()
                    .is_some_and(|r| r.owns(&token))
                {
                    return;
                }
                let Some(pending) = view.inputs.resolving.take() else {
                    return;
                };
                if !view.inputs.current(rev)
                    || view.source_profile() != Some(profile)
                    || view.mode != Mode::Normal
                    || view.player.phase() == Phase::Closed
                    || view.modal_open()
                    || view.choosing
                    || !view
                        .gallery
                        .album
                        .as_ref()
                        .and_then(|a| a.photo(slot))
                        .is_some_and(|p| Rc::ptr_eq(&file, &p))
                {
                    return;
                }
                let a = view.appearance;
                let Ok(input) = result.and_then(|input| {
                    input.check()?;
                    Ok(input)
                }) else {
                    view.message = Some(a.label(
                        "图片已更改或访问已到期，请重新选择。",
                        "Photo changed or access expired. Select again.",
                    ));
                    cx.notify();
                    return;
                };
                let Ok((revoke, withdrawn)) = withdrawal(&file.source) else {
                    return;
                };
                view.finish_progress(cx);
                let Some(request) = view.player.open(input.path.clone()) else {
                    return;
                };
                let id = request.id();
                let watch = cx.spawn_in(window, async move |weak, cx| {
                    let _ = withdrawn.recv().await;
                    let _ = weak.update_in(cx, |host, window, cx| {
                        let status = host
                            .appearance
                            .label("已断开图库。", "Gallery disconnected.");
                        host.stop_source_media(id, status, window, cx);
                    });
                });
                view.install_source_playback(
                    &request,
                    format!("{} · {}", file.title, a.label("远端图片", "Remote photo")),
                    Playing {
                        id,
                        profile,
                        input,
                        owner: Owner::Photo(pending),
                        _revoke: revoke,
                        _wake: watch,
                    },
                    window,
                    cx,
                );
                view.gallery.follow(Some(slot));
                view.start_request(request, window, cx);
            });
            drop(owner);
        })
        .detach();
    }

    pub(super) fn begin_source_media(
        &mut self,
        action: super::Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let a = self.appearance;
        let profile = self.source_profile();
        let Some(panel_profile) = self
            .sources
            .as_ref()
            .filter(|p| p.session.is_some() && p.selected.is_some())
            .map(|p| p.profile)
        else {
            return;
        };
        let Some(root) = self.source_root_for(profile, panel_profile, cx) else {
            if let Some(panel) = &mut self.sources {
                panel.notice = Some(a.label(
                    "当前窗口没有可用的普通资料或私有临时目录，无法点播。",
                    "No normal profile or private temp directory is available for playback.",
                ));
                cx.notify();
            }
            return;
        };
        let Some(panel) = &mut self.sources else {
            return;
        };
        let (Some(session), Some(index)) = (&mut panel.session, panel.selected) else {
            return;
        };
        let (source, job) = if action == super::Action::ApproveSplit {
            let Some(split) = panel.split.take() else {
                return;
            };
            match split.approve(session, index) {
                Ok(pair) => pair,
                Err(error) => {
                    panel.notice = Some(error.message(a.english()));
                    panel.mount(window, cx);
                    return;
                }
            }
        } else if action == super::Action::ApprovePlaylist {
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
        panel.reading = Some(source.clone());
        let check_source = source.clone();
        let stop_source = source.clone();
        self.spawn_source_job(
            SourceJob {
                profile,
                revision,
                updates,
                work,
                drained,
            },
            move |p| {
                p.reading
                    .as_ref()
                    .is_some_and(|r| Rc::ptr_eq(r, &check_source))
            },
            move || stop_source.revoke_all(),
            move |host, result, window, cx| {
                host.finish_source_media(source, revision, selection, result, window, cx);
            },
            window,
            cx,
        );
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
        let panel_profile = {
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
            panel.profile
        };
        let Some(profile) = self.validate_source_panel_profile(profile, panel_profile, revision)
        else {
            self.disconnect_changed_source_panel(window, cx);
            return;
        };
        let Some(panel) = &mut self.sources else {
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
            panel.disconnect_with_ui(cx);
            panel.notice = Some(a.label(
                "原点播会话已结束，请重新选择。",
                "Original playback session ended. Select again.",
            ));
            panel.mount(window, cx);
            return;
        }
        let mut input = match result {
            Ok(Prepared::Input(input)) => *input,
            Ok(Prepared::Manifest(plan)) => {
                let Some(row) = panel.selected else {
                    return;
                };
                match Playlist::review(session, row, *plan, revision) {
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
        let (wake, withdrawn) = async_channel::bounded(1);
        let notify = move || {
            let _ = wake.try_send(());
        };
        let registration = match &input.grant {
            input::Grant::Hls { group, .. } => group.on_revoke(notify),
            input::Grant::Split(pair) => pair.tracks.on_revoke(notify),
            _ => source.on_revoke(notify),
        };
        let Some(revoke) = registration.ok().filter(|_| input.check().is_ok()) else {
            self.reject_changed_source_stage(window, cx);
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
        let timeout = cx
            .background_executor()
            .timer(session.expires.saturating_duration_since(Instant::now()));
        let executor = cx.background_executor().clone();
        let (owner, feed) = match &mut input.grant {
            input::Grant::Hls {
                live: Some((_, next)),
                ..
            } => {
                let Some(feed) = next.take() else { return };
                (
                    Owner::Token(session.cancellation()),
                    Some(feed.run(session, executor)),
                )
            }
            _ => (Owner::Session(Box::new(session)), None),
        };
        let watch = cx.spawn_in(window, async move |weak, cx| {
            let revoked = futures::future::select(Box::pin(withdrawn.recv()), timeout);
            let interrupted = if let Some(feed) = feed {
                matches!(
                    futures::future::select(revoked, Box::pin(feed)).await,
                    futures::future::Either::Right(_)
                )
            } else {
                let _ = revoked.await;
                false
            };
            let _ = weak.update_in(cx, |host, window, cx| {
                let status = if interrupted {
                    host.appearance.label(
                        "直播更新中断或窗口不连续，已停止。请重新连接。",
                        "Live update stopped or sequence changed. Reconnect to resume.",
                    )
                } else {
                    host.appearance.label(
                        "来源授权已到期或撤销，已停止播放。",
                        "Source authorization expired or was revoked. Playback stopped.",
                    )
                };
                host.stop_source_media(id, status, window, cx);
            });
        });
        // Local imports may authorize photo operations and sidecars. This
        // one-use input grants neither. Keep locators out of the window title.
        self.install_source_playback(
            &request,
            a.label(
                "WebDAV 点播 · 从“浏览来源”可停止并断开",
                "WebDAV playback · Stop & disconnect from Browse sources",
            )
            .into(),
            Playing {
                id,
                profile,
                input,
                owner,
                _revoke: revoke,
                _wake: watch,
            },
            window,
            cx,
        );
        self.transport_selected(&request, true, cx);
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
        if let Some(Playing {
            input:
                Input {
                    grant: input::Grant::Photo(file),
                    ..
                },
            ..
        }) = &self.source_playback
        {
            self.disconnect_album(file.identity().source, window, cx);
        }
        // Invalidate the generation first, without reporting a user stop as
        // a decoder failure. Never let a late timeout stop a replacement load.
        self.transport_retired(id, cx);
        self.advance_script_media_load(cx);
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
        } else if !self.modal_open() && !self.gallery.any_focused(window, cx) {
            window.focus(self.entry_focus(), cx);
        }
        cx.notify();
    }
}
