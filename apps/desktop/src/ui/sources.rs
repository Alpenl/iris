//! Per-window, one-session source browser. A directory permission permits
//! listing one level at a time. Opening an individual file needs a second
//! decision and the viewer sees only its bounded, revocable byte reader.
mod album;
#[cfg(test)]
pub(in crate::ui) use album::tests::loopback_album;
pub(in crate::ui) use album::{Album, MAX_REMOTE_THUMBNAIL_BYTES};
mod archive;
mod http_url;
mod media;
pub(super) use media::{Playing, SourceRoot};
mod queue;
pub(super) use queue::RemoteQueue;
mod render;
mod save;
mod session;

#[cfg(all(test, feature = "devtools"))]
#[path = "../../../../tests/probes/webdav_viewer/source.rs"]
pub(super) mod viewer_probe;

use super::{
    Desktop,
    input::{Purpose, SingleLine},
};
use crate::startup::Mode;
use gpui::{Context, Entity, FocusHandle, KeyDownEvent, Task, WeakFocusHandle, Window, prelude::*};
use iris_app::{LoadId, Phase, resources::ReadSource};
use iris_base::rt::CancelToken;
use iris_plugin_host::webdav::{Error, Folder, Target};
use session::{Review, Session};
use std::{rc::Rc, time::Instant};

const PAGE: usize = 6;

pub(super) struct Panel {
    prior: WeakFocusHandle,
    field: Entity<SingleLine>,
    profile: Option<(u64, u64)>,
    review: Option<Review>,
    direct_review: Option<http_url::DirectReview>,
    direct_cancel: Option<CancelToken>,
    session: Option<Session>,
    offset: usize,
    selected: Option<usize>,
    save: Option<save::Save>,
    reading: Option<Rc<ReadSource>>,
    media_progress: Option<media::Progress>,
    playlist: Option<media::Playlist>,
    split: Option<media::Split>,
    playing: Option<LoadId>,
    archive: Option<archive::Browser>,
    notice: Option<&'static str>,
    controls: Rc<Vec<(Action, FocusHandle)>>,
    loading: Option<Task<()>>,
    deadline: Option<Task<()>>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Action {
    Archive(archive::Action),
    Check,
    CheckDirectUrl,
    Approve,
    ApproveDirectUrl,
    Back,
    Open,
    Viewers,
    Play,
    ChooseAudio,
    Audio(usize),
    ApproveSplit,
    Enqueue,
    Gallery,
    ApprovePlaylist,
    CancelPlay,
    Stop,
    SaveAs,
    Pair(save::PairAction),
    ConfirmSave,
    PauseSave,
    ResumeSave,
    KeepSave,
    RestoreSave,
    ReviewDiscard,
    DiscardSave,
    CancelSave,
    Row(usize),
    Up,
    Refresh,
    Previous,
    Next,
    Disconnect,
    Close,
}

fn message(error: Error, english: bool) -> &'static str {
    match (error, english) {
        (Error::Address, false) => "请填写有效的 HTTPS 目录地址。内网请填写 IP 地址和端口。",
        (Error::Address, true) => {
            "Enter a valid HTTPS folder URL. Use IP address and port for local networks."
        }
        (Error::Denied, false) => "来源拒绝访问或要求跳转。当前仅支持匿名只读访问。",
        (Error::Denied, true) => {
            "Source denied access or requested a redirect. Only anonymous read-only access is supported."
        }
        (Error::Cancelled, false) => "浏览授权已过期或已撤销，请重新确认地址。",
        (Error::Cancelled, true) => {
            "Browsing authorization expired or was revoked. Confirm the address again."
        }
        (Error::Transport, false) => "连接失败，请检查地址、证书和网络。此来源不允许自动跳转。",
        (Error::Transport, true) => {
            "Connection failed. Check the address, certificate, and network. Automatic redirects are disabled."
        }
        (Error::Limit, false) => "超过本次浏览容量，请断开并指定更深的起始目录。",
        (Error::Limit, true) => {
            "Listing capacity exceeded. Disconnect and specify a deeper starting folder."
        }
        (Error::Response, false) => "目录响应无效，请确认此服务支持 WebDAV。",
        (Error::Response, true) => {
            "Invalid directory response. Confirm that this service supports WebDAV."
        }
    }
}

impl Panel {
    fn editing(&self) -> bool {
        self.archive.is_none()
            && self.playing.is_none()
            && self.session.is_none()
            && self.review.is_none()
            && self.direct_review.is_none()
            && self.direct_cancel.is_none()
    }

    fn disconnect(&mut self) {
        self.cancel_reading();
        self.split = None;
        if let Some(cancel) = self.direct_cancel.take() {
            cancel.cancel();
        }
        self.direct_review = None;
        self.archive = None;
        self.save = None;
        self.session = None;
        self.deadline = None;
        self.loading = None;
        self.review = None;
        self.selected = None;
        self.offset = 0;
    }

    fn rebuild(&mut self, cx: &Context<Desktop>) -> FocusHandle {
        let mut controls = Vec::new();
        let mut add = |action| controls.push((action, cx.focus_handle()));
        if let Some(browser) = &self.archive {
            browser.controls(|command| add(Action::Archive(command)));
            if self.session.is_some() {
                add(Action::Disconnect);
            }
        } else if self.playing.is_some() {
            add(Action::Stop);
        } else if self.direct_cancel.is_some() {
            add(Action::CancelPlay);
        } else if self.direct_review.is_some() {
            add(Action::Back);
            add(Action::ApproveDirectUrl);
        } else if let Some(session) = &self.session {
            if self.reading.is_some() {
                add(Action::CancelPlay);
                if self.playlist.is_some() {
                    add(Action::ApprovePlaylist);
                }
            } else if self.loading.is_none() {
                if let Some(save) = &self.save {
                    save.controls(&mut add);
                } else if let Some(split) = &self.split {
                    split.controls(&mut add);
                } else if let Some(index) = self.selected {
                    add(Action::Back);
                    add(Action::Open);
                    add(Action::Viewers);
                    if media::offered(session, index) {
                        add(Action::Play);
                        if media::Split::offer(session, index).is_some() {
                            add(Action::ChooseAudio);
                        }
                        if !self.manifest_selected() {
                            add(Action::Enqueue);
                        }
                    }
                    add(Action::Archive(archive::Action::Browse));
                    add(Action::SaveAs);
                } else {
                    let len = session.rows().len();
                    for index in self.offset..(self.offset + PAGE).min(len) {
                        add(Action::Row(index));
                    }
                    if self.offset > 0 {
                        add(Action::Previous)
                    }
                    if self.offset + PAGE < len {
                        add(Action::Next)
                    }
                    if session.folder().parent().is_some() {
                        add(Action::Up)
                    }
                    if Album::offered(session) {
                        add(Action::Gallery);
                    }
                    add(Action::Refresh);
                }
            }
            add(Action::Disconnect);
        } else if self.review.is_some() {
            add(Action::Back);
            add(Action::Approve);
        } else {
            add(Action::Check);
            add(Action::CheckDirectUrl);
            add(Action::Archive(archive::Action::Pick));
        }
        add(Action::Close);
        let focus = if self.editing() {
            self.field.read(cx).focus.clone()
        } else {
            controls[0].1.clone()
        };
        // Each page has fresh handles. A retained accessibility action may
        // never resolve an index against another listing, even after refresh.
        self.controls = Rc::new(controls);
        focus
    }

    fn mount(&mut self, window: &mut Window, cx: &mut Context<Desktop>) {
        let focus = self.rebuild(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    fn selection_changed(
        &mut self,
        selection: session::SelectionKey,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        if let Some(session) = &mut self.session
            && selection.invalidate(session, &mut self.selected)
        {
            self.notice = Some("无法确认所选版本，已停止读取。请刷新目录后重新选择。");
            let fallback = self.rebuild(cx);
            let target = self
                .controls
                .iter()
                .find(|(action, _)| *action == Action::Refresh)
                .map_or(&fallback, |(_, handle)| handle);
            window.focus(target, cx);
        } else {
            let _ = self.rebuild(cx);
        }
        cx.notify();
    }

    fn return_to_row(&mut self, index: usize, window: &mut Window, cx: &mut Context<Desktop>) {
        self.selected = None;
        let fallback = self.rebuild(cx);
        let target = self
            .controls
            .iter()
            .find(|(action, _)| *action == Action::Row(index))
            .map_or(&fallback, |(_, handle)| handle);
        window.focus(target, cx);
        cx.notify();
    }
}

impl Desktop {
    pub(in crate::ui) fn source_profile(&self) -> Option<(u64, u64)> {
        self.profile
            .as_ref()
            .map(|p| (p.profile_id(), p.session_id()))
    }

    pub(super) fn begin_sources(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode != Mode::Normal
            || self.modal_open()
            || self.choosing
            || self.player.phase() == Phase::Closed
        {
            return;
        }
        self.cancel_preview(cx);
        self.cancel_speed(cx);
        self.gallery.cancel_drag(cx);
        let prior = window
            .focused(cx)
            .unwrap_or_else(|| self.focus.clone())
            .downgrade();
        let field = cx.new(|cx| SingleLine::new(Purpose::Source, cx));
        let mut panel = Panel {
            prior,
            field,
            profile: self.source_profile(),
            review: None,
            direct_review: None,
            direct_cancel: None,
            session: None,
            offset: 0,
            selected: None,
            save: None,
            archive: None,
            reading: None,
            media_progress: None,
            playlist: None,
            split: None,
            playing: self.source_playback.as_ref().map(|active| active.id),
            notice: None,
            controls: Rc::default(),
            loading: None,
            deadline: None,
        };
        panel.mount(window, cx);
        self.sources = Some(panel);
    }

    fn source_action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if self.document.is_some() || self.viewer_picker.is_some() {
            return;
        }
        let a = self.appearance;
        let profile = self.source_profile();
        let Some(panel) = &mut self.sources else {
            return;
        };
        if !panel.controls.iter().any(|(key, _)| *key == action) {
            return;
        }
        if action == Action::Close
            || self.mode != Mode::Normal
            || self.player.phase() == Phase::Closed
            || profile != panel.profile
        {
            let prior = panel.prior.upgrade().unwrap_or_else(|| self.focus.clone());
            self.sources = None;
            window.focus(&prior, cx);
            cx.notify();
            return;
        }

        panel.notice = None;
        let mut load = None;
        match action {
            Action::Close => return,
            Action::Disconnect => {
                if let Some(id) = panel.session.as_ref().map(Session::id) {
                    self.remote_queue.revoke_source(id);
                }
                panel.disconnect();
            }
            Action::Archive(command) => {
                panel.archive_action(command, window, cx);
                return;
            }
            Action::ChooseAudio => {
                if let (Some(session), Some(video)) = (&panel.session, panel.selected) {
                    panel.split = media::Split::offer(session, video);
                }
            }
            Action::Audio(row) => {
                if let Some(split) = &mut panel.split {
                    split.audio = Some(row);
                }
            }
            Action::Play | Action::ApprovePlaylist | Action::ApproveSplit => {
                self.begin_source_media(action, window, cx);
                return;
            }
            Action::Gallery => {
                let Some(scope) = profile else { return };
                let Some(session) = panel.session.take() else {
                    return;
                };
                match Album::new(session, scope) {
                    Ok(album) => {
                        self.sources = None;
                        self.present_album(album, window, cx);
                    }
                    Err(error) => {
                        panel.disconnect();
                        panel.notice = Some(message(error, a.english()));
                        panel.mount(window, cx);
                    }
                }
                return;
            }
            Action::Enqueue => {
                self.enqueue_source_row(window, cx);
                return;
            }
            Action::CancelPlay => {
                if let Some(cancel) = panel.direct_cancel.take() {
                    cancel.cancel();
                    panel.loading = None;
                    panel.media_progress = None;
                }
                panel.cancel_reading();
            }
            Action::Stop => {
                let Some(id) = panel.playing else { return };
                self.sources = None;
                let status = a.label(
                    "已停止点播并断开来源。",
                    "Stopped playback and disconnected from source.",
                );
                self.stop_source_media(id, status, window, cx);
                cx.notify();
                return;
            }
            Action::Check => {
                let draft = &panel.field.read(cx).draft;
                if draft.mark.is_some() || draft.error.is_some() {
                    return;
                }
                match Review::new(&draft.text) {
                    Ok(review) => panel.review = Some(review),
                    Err(error) => panel.notice = Some(message(error, a.english())),
                }
            }
            Action::CheckDirectUrl => {
                let draft = &panel.field.read(cx).draft;
                if draft.mark.is_some() || draft.error.is_some() {
                    return;
                }
                match http_url::DirectReview::new(&draft.text) {
                    Ok(review) => panel.direct_review = Some(review),
                    Err(error) => panel.notice = Some(error.message(a.english())),
                }
            }
            Action::ApproveDirectUrl => {
                let Some(review) = panel.direct_review.take() else {
                    return;
                };
                self.begin_direct_media(review, window, cx);
                return;
            }
            Action::Approve => {
                let Some(review) = panel.review.take() else {
                    return;
                };
                match review.approve(profile.map_or(0, |p| p.0)) {
                    Ok(session) => {
                        load = Some(session.folder().clone());
                        let expires = session.expires;
                        let id = session.id();
                        let wait = cx
                            .background_executor()
                            .timer(expires.saturating_duration_since(Instant::now()));
                        panel.deadline = Some(cx.spawn_in(window, async move |weak, cx| {
                            wait.await;
                            let _ = weak.update_in(cx, |host, window, cx| {
                                let english = host.appearance.english();
                                if let Some(panel) = &mut host.sources
                                    && panel.session.as_ref().is_some_and(|s| s.id() == id)
                                {
                                    panel.disconnect();
                                    panel.notice = Some(message(Error::Cancelled, english));
                                    if host.document.is_none() && host.viewer_picker.is_none() {
                                        panel.mount(window, cx);
                                    } else {
                                        // The foreground review owns focus until closed.
                                        let _ = panel.rebuild(cx);
                                        cx.notify();
                                    }
                                }
                            });
                        }));
                        panel.session = Some(session);
                    }
                    Err(error) => panel.notice = Some(message(error, a.english())),
                }
            }
            Action::Back if panel.split.is_some() => {
                if let Some(split) = &mut panel.split
                    && split.audio.take().is_none()
                {
                    panel.split = None;
                }
            }
            Action::Back => {
                if let Some(index) = panel.selected {
                    panel.return_to_row(index, window, cx);
                    return;
                }
                panel.review = None;
                panel.direct_review = None;
            }
            Action::Row(index) => {
                let Some(item) = panel.session.as_ref().and_then(|s| s.rows().get(index)) else {
                    return;
                };
                match &item.target {
                    Target::Folder(folder) => load = Some(folder.clone()),
                    Target::File {
                        size: Some(1..),
                        etag: Some(_),
                        ..
                    } => panel.selected = Some(index),
                    _ => panel.notice = Some(a.label(
                        "文件为空，或来源未提供完整大小与固定版本。仅可浏览。",
                        "File is empty or lacks a complete size and strong revision. Browse-only.",
                    )),
                }
                if panel.notice.is_some() {
                    cx.notify();
                    return;
                }
            }
            Action::SaveAs
            | Action::Pair(_)
            | Action::ConfirmSave
            | Action::PauseSave
            | Action::ResumeSave
            | Action::KeepSave
            | Action::RestoreSave
            | Action::ReviewDiscard
            | Action::DiscardSave
            | Action::CancelSave => {
                panel.save_action(action, self.profile.clone(), window, cx);
                return;
            }
            Action::Viewers => {
                let (Some(session), Some(index)) = (&mut panel.session, panel.selected) else {
                    return;
                };
                match session.open(index) {
                    Ok(file) => {
                        self.authorized_viewers(file.source, file.title, file.expires, window, cx);
                        return;
                    }
                    Err(error) => panel.notice = Some(message(error, a.english())),
                }
            }
            Action::Open => {
                let (Some(session), Some(index)) = (&mut panel.session, panel.selected) else {
                    return;
                };
                let Some(item) = session.rows().get(index) else {
                    return;
                };
                let Target::File {
                    size: Some(size), ..
                } = &item.target
                else {
                    return;
                };
                if let Some(reason) = Self::pdf_selection_error(&item.name, *size, cx) {
                    panel.notice = Some(reason);
                    cx.notify();
                    return;
                }
                match session.open(index) {
                    Ok(file) => {
                        panel.return_to_row(index, window, cx);
                        self.open_authorized_pdf(
                            file.title,
                            file.source,
                            file.size,
                            file.expires,
                            window,
                            cx,
                        );
                        return;
                    }
                    Err(Error::Response) => {
                        panel.notice = Some(a.label(
                            "无法锁定此文件的版本，请返回目录刷新后再试。",
                            "Could not lock this file's revision. Return to the directory, refresh, and try again.",
                        ))
                    }
                    Err(error) => panel.notice = Some(message(error, a.english())),
                }
            }
            Action::Previous | Action::Next if panel.split.is_some() => {
                if let Some(split) = &mut panel.split {
                    split.offset = if action == Action::Next {
                        split.offset + PAGE
                    } else {
                        split.offset.saturating_sub(PAGE)
                    };
                }
            }
            Action::Previous => panel.offset = panel.offset.saturating_sub(PAGE),
            Action::Next => panel.offset += PAGE,
            Action::Refresh => load = panel.session.as_ref().map(|s| s.folder().clone()),
            Action::Up => load = panel.session.as_ref().and_then(|s| s.folder().parent()),
        }
        if let Some(folder) = load {
            self.read_source(folder, window, cx);
        } else {
            panel.mount(window, cx);
        }
    }

    fn read_source(&mut self, folder: Folder, window: &mut Window, cx: &mut Context<Self>) {
        let english = self.appearance.english();
        let Some(panel) = &mut self.sources else {
            return;
        };
        let Some(session) = &panel.session else {
            return;
        };
        let request = match session.request(folder) {
            Ok(request) => request,
            Err(error) => {
                panel.disconnect();
                panel.notice = Some(message(error, english));
                panel.mount(window, cx);
                return;
            }
        };
        let work = cx.background_executor().spawn(async move { request.run() });
        let id = session.id();
        panel.loading = Some(cx.spawn_in(window, async move |weak, cx| {
            let result = work.await;
            let _ = weak.update_in(cx, |host, window, cx| {
                let english = host.appearance.english();
                let profile = host.source_profile();
                let Some(panel) = &mut host.sources else {
                    return;
                };
                if panel.session.as_ref().is_none_or(|s| s.id() != id) || panel.loading.is_none() {
                    return;
                }
                panel.loading = None;
                let Some(session) = &mut panel.session else {
                    return;
                };
                let result = if host.mode == Mode::Normal && profile == panel.profile {
                    result.and_then(|listing| session.receive(listing))
                } else {
                    Err(Error::Cancelled)
                };
                match result {
                    Ok(()) => panel.offset = 0,
                    Err(error) => {
                        panel.disconnect();
                        panel.notice = Some(message(error, english));
                    }
                }
                panel.mount(window, cx);
            });
        }));
        panel.mount(window, cx);
    }

    pub(super) fn sources_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &self.sources else { return };
        let field = panel.field.read(cx);
        let key = &event.keystroke;
        if key.modifiers.control
            || key.modifiers.platform
            || key.modifiers.alt
            || (panel.editing() && field.draft.mark.is_some())
        {
            return;
        }
        match key.key.as_str() {
            "tab" | "f6" => {
                let handles = panel
                    .editing()
                    .then_some(&field.focus)
                    .into_iter()
                    .chain(panel.controls.iter().map(|(_, h)| h))
                    .collect::<Vec<_>>();
                let n = handles.len();
                let next = handles
                    .iter()
                    .position(|h| h.is_focused(window))
                    .map_or(0, |i| (i + if key.modifiers.shift { n - 1 } else { 1 }) % n);
                let focus = handles[next].clone();
                window.focus(&focus, cx);
            }
            "escape" if !event.is_held => {
                let action = if let Some(browser) = &panel.archive {
                    Action::Archive(browser.escape())
                } else if panel.reading.is_some() || panel.direct_cancel.is_some() {
                    Action::CancelPlay
                } else if panel.save.is_some() {
                    Action::CancelSave
                } else if panel.review.is_some()
                    || panel.direct_review.is_some()
                    || panel.selected.is_some()
                {
                    Action::Back
                } else {
                    Action::Close
                };
                self.source_action(action, window, cx);
            }
            "enter" if panel.editing() && field.focus.is_focused(window) && !event.is_held => {
                self.source_action(Action::Check, window, cx);
            }
            // GPUI sends focused button activation once, on key up.
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }
}
