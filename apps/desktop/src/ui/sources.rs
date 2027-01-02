//! Per-window, one-session source browser (anonymous or authenticated WebDAV).
//! A directory permission permits listing one level at a time. Opening an
//! individual file needs a second decision and the viewer sees only its
//! bounded, revocable byte reader.
mod album;
#[cfg(test)]
pub(in crate::ui) use album::tests::loopback_album;
pub(in crate::ui) use album::{Album, MAX_REMOTE_THUMBNAIL_BYTES};
mod archive;
mod http_url;
mod media;
pub(super) use media::{Playing, SourceRoot};
mod provider;
#[cfg(test)]
pub(in crate::ui) use provider::tests::{probe_connection, probe_listing};
mod queue;
pub(super) use queue::RemoteQueue;
mod render;
mod save;
#[cfg(feature = "devtools")]
use save::offline;
pub(in crate::ui) use save::target::is_reserved_device_name;
mod session;
#[cfg(test)]
pub(in crate::ui) use session::{
    Session as TestWebDavSession,
    tests::{TestMemoryVault, assert_auth_required, auth_loopback, listed_session},
};

#[cfg(all(test, feature = "devtools"))]
#[path = "../../../../tests/probes/webdav_viewer/source.rs"]
pub(super) mod viewer_probe;

use super::{
    Desktop,
    input::{Purpose, SingleLine},
    plugins::{SourceLease, SourceOffer},
};
use crate::startup::Mode;
use gpui::{Context, Entity, FocusHandle, KeyDownEvent, Task, WeakFocusHandle, Window, prelude::*};
use iris_app::{
    LoadId, Phase,
    resources::{ReadSource, related::RelatedSelection},
};
use iris_base::rt::CancelToken;
use iris_plugin_host::webdav::{AuthError, Entry, Error, Folder, Target, WebDavAuth};
use render::{AuthField, AuthFieldKind};
use session::{Review, Session};
use std::{rc::Rc, sync::Arc};

const PAGE: usize = 6;
const RELATED_MAX_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
enum FolderNav {
    Enter,
    Refresh,
    Up(String),
}

fn clamp_page_offset(offset: usize, len: usize) -> usize {
    let max_offset = (len.saturating_sub(1) / PAGE) * PAGE;
    (offset / PAGE * PAGE).min(max_offset)
}

fn resolve_folder_nav(
    rows: &[Entry],
    current_offset: usize,
    nav: &FolderNav,
) -> (usize, Option<usize>) {
    match nav {
        FolderNav::Enter => (0, None),
        FolderNav::Refresh => (clamp_page_offset(current_offset, rows.len()), None),
        FolderNav::Up(exited_url) => {
            let found = rows.iter().position(|entry| {
                matches!(&entry.target, Target::Folder(folder) if folder.url().as_str() == exited_url)
            });
            match found {
                Some(idx) => ((idx / PAGE) * PAGE, Some(idx)),
                None => (0, None),
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum AuthMode {
    #[default]
    Anonymous,
    Auto,
    Digest,
    Basic,
}

impl AuthMode {
    pub(super) const ALL: [Self; 4] = [Self::Anonymous, Self::Auto, Self::Digest, Self::Basic];

    pub(super) fn next(self) -> Self {
        match self {
            Self::Anonymous => Self::Auto,
            Self::Auto => Self::Digest,
            Self::Digest => Self::Basic,
            Self::Basic => Self::Anonymous,
        }
    }

    pub(super) fn requires_credentials(self) -> bool {
        self != Self::Anonymous
    }

    pub(super) fn short_label(self, english: bool) -> &'static str {
        let (zh, en) = match self {
            Self::Anonymous => ("匿名", "Anonymous"),
            Self::Auto => ("自动", "Auto"),
            Self::Digest => ("Digest", "Digest"),
            Self::Basic => ("Basic", "Basic"),
        };
        if english { en } else { zh }
    }

    pub(super) fn label(self, english: bool) -> &'static str {
        let (zh, en) = match self {
            Self::Anonymous => ("匿名只读", "Anonymous"),
            Self::Auto => ("自动（优先 Digest）", "Auto (Digest preferred)"),
            Self::Digest => ("HTTP Digest", "HTTP Digest"),
            Self::Basic => ("HTTP Basic", "HTTP Basic"),
        };
        if english { en } else { zh }
    }

    pub(super) fn button_label(self, english: bool) -> String {
        if english {
            format!("Auth mode: {}", self.label(true))
        } else {
            format!("身份验证：{}", self.label(false))
        }
    }

    pub(super) fn build_auth(
        self,
        username: &str,
        password: &str,
    ) -> Result<WebDavAuth, AuthError> {
        match self {
            Self::Anonymous => Ok(WebDavAuth::Anonymous),
            Self::Basic => WebDavAuth::basic(username, password),
            Self::Digest => WebDavAuth::digest(username, password),
            Self::Auto => WebDavAuth::auto(username, password),
        }
    }
}

struct RelatedCandidate {
    row: usize,
    name: String,
    digest: String,
    approved: bool,
}

struct RelatedDraft {
    listing: (u64, u64),
    root: usize,
    candidates: Vec<RelatedCandidate>,
}

fn sha256_stem(name: &str) -> Option<&str> {
    let stem = name.split('.').next().unwrap_or(name);
    (stem.len() == 64
        && stem
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
    .then_some(stem)
}

impl RelatedDraft {
    fn has_offer(session: &Session, root: usize) -> bool {
        !media::Split::has_offer(session, root)
            && session.index.related_rows.iter().any(|&row| row != root)
    }

    fn offer(session: &Session, root: usize) -> Option<Self> {
        if media::Split::has_offer(session, root) {
            return None;
        }
        let rows = session.rows();
        let candidates: Vec<_> = session
            .index
            .related_rows
            .iter()
            .copied()
            .filter(|&row| row != root)
            .take(PAGE)
            .filter_map(|row| {
                let entry = rows.get(row)?;
                let digest = sha256_stem(&entry.name)?;
                Some(RelatedCandidate {
                    row,
                    name: entry.name.clone(),
                    digest: digest.to_owned(),
                    approved: false,
                })
            })
            .collect();
        (!candidates.is_empty()).then(|| Self {
            listing: session.listing_id(),
            root,
            candidates,
        })
    }
}

pub(super) struct Panel {
    prior: WeakFocusHandle,
    field: Entity<SingleLine>,
    auth_mode: AuthMode,
    username: Entity<AuthField>,
    password: Entity<AuthField>,
    profile: Option<(u64, u64)>,
    providers: Vec<SourceOffer>,
    scan: Option<Task<()>>,
    provider: Option<SourceLease>,
    review: Option<Review>,
    direct_review: Option<http_url::DirectReview>,
    direct_cancel: Option<CancelToken>,
    session: Option<Session>,
    offset: usize,
    selected: Option<usize>,
    related_draft: Option<RelatedDraft>,
    related_selection: Option<RelatedSelection>,
    save: Option<save::Save>,
    #[cfg(feature = "devtools")]
    offline: Option<offline::Save>,
    reading: Option<Rc<ReadSource>>,
    media_progress: Option<media::Progress>,
    playlist: Option<media::Playlist>,
    split: Option<media::Split>,
    playing: Option<LoadId>,
    archive: Option<archive::Browser>,
    notice: Option<&'static str>,
    controls: Rc<Vec<(Action, FocusHandle)>>,
    loading: Option<Task<()>>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Action {
    Archive(archive::Action),
    EnableSource(usize),
    ManageSources,
    ChangeSource,
    #[cfg(feature = "devtools")]
    Offline(offline::Action),
    CycleAuthMode,
    Check,
    CheckDirectUrl,
    Approve,
    ApproveDirectUrl,
    Back,
    Viewers,
    ChooseRelated,
    ToggleRelated(usize),
    ApproveRelated,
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
    SwitchAccount,
    Disconnect,
    Close,
}

/// Where a control stands in the panel, in reading order. The keyboard moves
/// in the same order.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum Place {
    Back,
    Field,
    Row,
    Turn,
    Choice,
    Aside,
    Answer,
    Main,
    Header,
}

impl Action {
    fn place(self) -> Place {
        use archive::Action as Book;
        use save::PairAction as Pair;
        match self {
            #[cfg(feature = "devtools")]
            Self::Offline(action) => action.place(),
            #[cfg(feature = "devtools")]
            Self::Archive(Book::Play) => Place::Main,
            #[cfg(feature = "devtools")]
            Self::Archive(Book::Probe) => Place::Choice,
            Self::Back | Self::Up | Self::Archive(Book::Back) => Place::Back,
            Self::CycleAuthMode => Place::Field,
            Self::Row(_)
            | Self::Audio(_)
            | Self::ToggleRelated(_)
            | Self::Archive(Book::Row(_)) => Place::Row,
            Self::Previous | Self::Next | Self::Archive(Book::Previous | Book::Next) => Place::Turn,
            Self::EnableSource(_)
            | Self::ManageSources
            | Self::ChangeSource
            | Self::Viewers
            | Self::ChooseRelated
            | Self::ChooseAudio
            | Self::SaveAs
            | Self::Archive(Book::Browse) => Place::Choice,
            Self::SwitchAccount | Self::Disconnect | Self::Archive(Book::Pick) => Place::Aside,
            Self::CheckDirectUrl
            | Self::Enqueue
            | Self::Gallery
            | Self::CancelPlay
            | Self::Stop
            | Self::PauseSave
            | Self::KeepSave
            | Self::ReviewDiscard
            | Self::CancelSave
            | Self::Archive(Book::Exit) => Place::Answer,
            Self::Pair(Pair::Confirm | Pair::Restore) => Place::Main,
            Self::Pair(_) => Place::Answer,
            Self::Check
            | Self::Approve
            | Self::ApproveDirectUrl
            | Self::ApproveRelated
            | Self::ApproveSplit
            | Self::ApprovePlaylist
            | Self::Play
            | Self::ConfirmSave
            | Self::ResumeSave
            | Self::RestoreSave
            | Self::DiscardSave
            | Self::Archive(Book::Approve | Book::Preview) => Place::Main,
            Self::Refresh | Self::Close => Place::Header,
        }
    }
}

fn message(error: Error, english: bool) -> &'static str {
    if english {
        match error {
            Error::Address => {
                "Enter a valid HTTPS folder URL. Use IP address and port for local networks."
            }
            Error::AuthRequired => {
                "Authentication required or credentials rejected. Choose an authentication mode and enter username and password."
            }
            Error::Denied => {
                "Source denied access or requested a redirect. Automatic redirects are not allowed."
            }
            Error::Cancelled => {
                "Browsing authorization expired or was revoked. Confirm the address again."
            }
            Error::Transport => {
                "Connection failed. Check the address, certificate, and network. Automatic redirects are disabled."
            }
            Error::Limit => {
                "Listing capacity exceeded. Disconnect and specify a deeper starting folder."
            }
            Error::Response => {
                "Invalid directory response. Confirm that this service supports WebDAV."
            }
        }
    } else {
        match error {
            Error::Address => "请填写有效的 HTTPS 目录地址。内网请填写 IP 地址和端口。",
            Error::AuthRequired => {
                "来源需要身份验证，或凭据无效。请选择验证方式并输入用户名和密码后重试。"
            }
            Error::Denied => "来源拒绝访问或要求跳转。此来源不支持自动跳转。",
            Error::Cancelled => "浏览授权已过期或已撤销，请重新确认地址。",
            Error::Transport => "连接失败，请检查地址、证书和网络。此来源不允许自动跳转。",
            Error::Limit => "超过本次浏览容量，请断开并指定更深的起始目录。",
            Error::Response => "目录响应无效，请确认此服务支持 WebDAV。",
        }
    }
}

impl Panel {
    fn session_id(&self) -> Option<u64> {
        #[cfg(feature = "devtools")]
        if let Some(id) = self.offline.as_ref().and_then(offline::Save::session_id) {
            return Some(id);
        }
        self.session.as_ref().map(Session::id)
    }

    fn editing(&self) -> bool {
        #[cfg(feature = "devtools")]
        if self.offline.is_some() {
            return false;
        }
        self.archive.is_none()
            && self.playing.is_none()
            && self.session.is_none()
            && self.review.is_none()
            && self.direct_review.is_none()
            && self.direct_cancel.is_none()
    }

    fn disconnect(&mut self) {
        self.disconnect_with_dispatcher(None);
    }

    fn disconnect_with_dispatcher(&mut self, dispatcher: Option<session::RevokeDispatcher>) {
        self.cancel_reading();
        if let Some(related) = self.related_selection.take() {
            related.cancel();
        }
        self.related_draft = None;
        self.split = None;
        if let Some(cancel) = self.direct_cancel.take() {
            cancel.cancel();
        }
        self.direct_review = None;
        self.archive = None;
        self.save = None;
        #[cfg(feature = "devtools")]
        {
            self.offline = None;
        }
        if let Some(mut session) = self.session.take() {
            if let Some(dispatcher) = dispatcher {
                session.revoke_with_dispatcher(dispatcher);
            } else {
                session.revoke();
            }
        }
        if let Some(provider) = self.provider.take() {
            provider.lifetime.0.cancel();
        }
        self.auth_mode = AuthMode::Anonymous;
        self.loading = None;
        self.review = None;
        self.selected = None;
        self.offset = 0;
    }

    fn disconnect_with_ui(&mut self, cx: &mut Context<Desktop>) {
        let bg = cx.background_executor().clone();
        let dispatcher: session::RevokeDispatcher = Arc::new(move |job| {
            bg.spawn(async move { job() }).detach();
        });
        self.disconnect_with_dispatcher(Some(dispatcher));
        self.username
            .update(cx, |field, cx| field.clear_and_zero(cx));
        self.password
            .update(cx, |field, cx| field.clear_and_zero(cx));
    }

    fn rebuild(&mut self, cx: &Context<Desktop>) -> FocusHandle {
        let mut controls: Vec<(Action, FocusHandle)> = Vec::new();
        let mut add = |action| controls.push((action, cx.focus_handle()));
        #[cfg(feature = "devtools")]
        if let Some(save) = &self.offline {
            save.controls(&mut add);
            add(Action::Close);
            return self.bind_controls(controls, cx);
        }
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
            #[cfg(feature = "devtools")]
            if self.archive_profile().is_some()
                && self
                    .direct_review
                    .as_ref()
                    .is_some_and(http_url::DirectReview::allows_archive)
            {
                add(Action::Archive(archive::Action::Probe));
            }
            add(Action::ApproveDirectUrl);
        } else if let Some(session) = &self.session {
            if self.reading.is_some() {
                add(Action::CancelPlay);
                if self.playlist.is_some() {
                    #[cfg(feature = "devtools")]
                    if session.confirmed_local()
                        && !session.is_authenticated()
                        && self.profile.is_some()
                    {
                        add(Action::Offline(offline::Action::Review));
                    }
                    add(Action::ApprovePlaylist);
                }
            } else if self.loading.is_none() {
                if let Some(save) = &self.save {
                    save.controls(&mut add);
                } else if let Some(split) = &self.split {
                    split.controls(&mut add);
                } else if let Some(draft) = &self.related_draft {
                    add(Action::Back);
                    for index in 0..draft.candidates.len() {
                        add(Action::ToggleRelated(index));
                    }
                    add(Action::ApproveRelated);
                } else if let Some(index) = self.selected {
                    add(Action::Back);
                    add(Action::Viewers);
                    if !self.manifest_selected() && RelatedDraft::has_offer(session, index) {
                        add(Action::ChooseRelated);
                    }
                    if media::offered(session, index) {
                        add(Action::Play);
                        if media::Split::has_offer(session, index) {
                            add(Action::ChooseAudio);
                        }
                        if !self.manifest_selected() {
                            add(Action::Enqueue);
                        }
                    }
                    if self.archive_profile().is_some() {
                        add(Action::Archive(archive::Action::Browse));
                    }
                    add(Action::SaveAs);
                } else {
                    let len = session.rows().len();
                    self.offset = clamp_page_offset(self.offset, len);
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
            if self
                .provider
                .as_ref()
                .is_some_and(|p| p.offer.supports_login)
            {
                add(Action::SwitchAccount);
            }
            add(Action::Disconnect);
        } else if self.review.is_some() {
            if self.loading.is_some() {
                add(Action::Disconnect);
            } else {
                add(Action::Back);
                add(Action::Approve);
            }
        } else {
            if let Some(provider) = &self.provider {
                if provider.offer.supports_login {
                    add(Action::CycleAuthMode);
                }
                add(Action::Check);
                add(Action::ChangeSource);
            } else if self.scan.is_none() {
                for index in 0..self.providers.len() {
                    add(Action::EnableSource(index));
                }
                add(Action::ManageSources);
            }
            add(Action::CheckDirectUrl);
            if self.archive_profile().is_some() {
                add(Action::Archive(archive::Action::Pick));
            }
        }
        add(Action::Close);
        self.bind_controls(controls, cx)
    }

    fn bind_controls(
        &mut self,
        mut controls: Vec<(Action, FocusHandle)>,
        cx: &Context<Desktop>,
    ) -> FocusHandle {
        controls.sort_by_key(|(action, _)| action.place());
        let focus = if self.editing() {
            self.field.read(cx).focus.clone()
        } else {
            // A list starts on its first row. Anything else starts on the way
            // back or the first answer, never on giving up the session.
            let at = |wanted: fn(Place) -> bool| {
                controls
                    .iter()
                    .position(|(action, _)| wanted(action.place()))
            };
            let first = at(|place| place == Place::Row)
                .or_else(|| at(|place| place != Place::Aside))
                .unwrap_or(0);
            controls[first].1.clone()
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

    fn focus_action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Desktop>) {
        let fallback = self.rebuild(cx);
        let target = self
            .controls
            .iter()
            .find(|(key, _)| *key == action)
            .map_or(&fallback, |(_, handle)| handle);
        window.focus(target, cx);
        cx.notify();
    }

    /// Choosing a mode without an account wipes what was typed for one.
    fn set_auth_mode(&mut self, mode: AuthMode, window: &mut Window, cx: &mut Context<Desktop>) {
        self.auth_mode = mode;
        if !mode.requires_credentials() {
            self.username.update(cx, |f, cx| f.clear_and_zero(cx));
            self.password.update(cx, |f, cx| f.clear_and_zero(cx));
        }
        self.focus_action(Action::CycleAuthMode, window, cx);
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
            self.related_draft = None;
            if let Some(related) = self.related_selection.take() {
                related.cancel();
            }
            self.notice = Some("无法确认所选版本，已停止读取。请刷新目录后重新选择。");
            self.focus_action(Action::Refresh, window, cx);
        } else {
            let _ = self.rebuild(cx);
            cx.notify();
        }
    }

    fn return_to_row(&mut self, index: usize, window: &mut Window, cx: &mut Context<Desktop>) {
        self.selected = None;
        self.related_draft = None;
        self.focus_action(Action::Row(index), window, cx);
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
        let appearance = self.appearance;
        let field = cx.new(|cx| {
            let english = appearance.english();
            SingleLine::new(Purpose::Source { english }, cx)
        });
        let username = cx.new(|cx| AuthField::new(AuthFieldKind::Username, appearance, cx));
        let password = cx.new(|cx| AuthField::new(AuthFieldKind::Password, appearance, cx));
        let mut panel = Panel {
            prior,
            field,
            auth_mode: AuthMode::Anonymous,
            username,
            password,
            profile: self.source_profile(),
            providers: Vec::new(),
            scan: None,
            provider: None,
            review: None,
            direct_review: None,
            direct_cancel: None,
            session: None,
            offset: 0,
            selected: None,
            related_draft: None,
            related_selection: None,
            save: None,
            #[cfg(feature = "devtools")]
            offline: None,
            archive: None,
            reading: None,
            media_progress: None,
            playlist: None,
            split: None,
            playing: self.source_playback.as_ref().map(|active| active.id),
            notice: None,
            controls: Rc::default(),
            loading: None,
        };
        if panel.playing.is_none()
            && let Some(scan) = self.scan_source_providers(cx)
        {
            panel.scan = Some(cx.spawn_in(window, async move |view, cx| {
                let result = scan.await;
                let _ = view.update_in(cx, |host, _, cx| {
                    let profile = host.source_profile();
                    let Some(panel) = &mut host.sources else {
                        return;
                    };
                    if panel.profile != profile || panel.scan.is_none() {
                        return;
                    }
                    panel.scan = None;
                    match result {
                        Ok(offers) => panel.providers = offers,
                        Err(_) => {
                            panel.notice = Some(host.appearance.label(
                                "无法核验来源插件，请打开插件中心检查。",
                                "Could not verify source plugins. Check Plugin center.",
                            ))
                        }
                    }
                    if panel.editing() {
                        let _ = panel.rebuild(cx);
                        cx.notify();
                    }
                });
            }));
        }
        panel.mount(window, cx);
        self.sources = Some(panel);
    }

    /// Synchronously cancels all WebDAV browsing/reading grants, zeroes auth
    /// inputs, and dispatches OS credential vault cleanup onto GPUI's
    /// background executor so window close never blocks the UI thread.
    pub(super) fn stop_sources(&mut self, cx: &mut Context<Self>) {
        if let Some(mut panel) = self.sources.take() {
            panel.disconnect_with_ui(cx);
        }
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
            if let Some(id) = panel.session_id() {
                if action == Action::Close
                    && self.mode == Mode::Normal
                    && self.player.phase() != Phase::Closed
                    && profile == panel.profile
                    && panel
                        .session
                        .as_ref()
                        .is_some_and(|s| !s.is_authenticated())
                {
                    // Only explicitly queued files retain a provider reference.
                    // Drop the browser now, revoking every unqueued selection.
                    panel.session = None;
                    panel.provider = None;
                } else {
                    self.remote_queue.revoke_source(id);
                }
            }
            panel.disconnect_with_ui(cx);
            let prior = panel.prior.upgrade().unwrap_or_else(|| self.focus.clone());
            self.sources = None;
            window.focus(&prior, cx);
            cx.notify();
            return;
        }

        panel.notice = None;
        let mut load: Option<(Folder, FolderNav)> = None;
        match action {
            Action::Close => return,
            Action::EnableSource(index) => {
                let Some(offer) = panel.providers.get(index).cloned() else {
                    return;
                };
                self.enable_source_provider(offer, false, window, cx);
                return;
            }
            Action::ManageSources => {
                self.stop_sources(cx);
                self.begin_plugins(window, cx);
                return;
            }
            Action::ChangeSource => panel.disconnect_with_ui(cx),
            Action::CycleAuthMode => {
                panel.set_auth_mode(panel.auth_mode.next(), window, cx);
                return;
            }
            Action::SwitchAccount => {
                let Some(offer) = panel.provider.as_ref().map(|lease| lease.offer.clone()) else {
                    return;
                };
                if let Some(id) = panel.session_id() {
                    self.remote_queue.revoke_source(id);
                }
                panel.disconnect_with_ui(cx);
                self.enable_source_provider(offer, true, window, cx);
                return;
            }
            Action::Disconnect => {
                if let Some(id) = panel.session_id() {
                    self.remote_queue.revoke_source(id);
                }
                panel.disconnect_with_ui(cx);
            }
            #[cfg(feature = "devtools")]
            Action::Archive(archive::Action::Play) => {
                self.play_hls_archive(window, cx);
                return;
            }
            Action::Archive(command) => {
                if command == archive::Action::Pick {
                    panel.disconnect_with_ui(cx);
                }
                panel.archive_action(command, window, cx);
                return;
            }
            #[cfg(feature = "devtools")]
            Action::Offline(command) => {
                self.hls_save_action(command, window, cx);
                return;
            }
            Action::ChooseRelated => {
                if let (Some(session), Some(root)) = (&panel.session, panel.selected) {
                    panel.related_draft = RelatedDraft::offer(session, root);
                }
            }
            Action::ToggleRelated(idx) => {
                if let Some(draft) = &mut panel.related_draft
                    && let Some(item) = draft.candidates.get_mut(idx)
                {
                    item.approved = !item.approved;
                }
                panel.focus_action(Action::ToggleRelated(idx), window, cx);
                return;
            }
            Action::ApproveRelated => {
                let Some(draft) = panel.related_draft.take() else {
                    return;
                };
                let Some(session) = &mut panel.session else {
                    return;
                };
                if draft.listing != session.listing_id() || panel.selected != Some(draft.root) {
                    panel.notice = Some(a.label(
                        "目录列表已更新，关联授权已取消。请重新选择。",
                        "Directory listing changed; related authorization cancelled.",
                    ));
                } else {
                    let deps: Vec<(Option<usize>, String)> = draft
                        .candidates
                        .iter()
                        .map(|item| (item.approved.then_some(item.row), item.digest.clone()))
                        .collect();
                    match session.open_related(draft.root, &deps, RELATED_MAX_BYTES) {
                        Ok(selection) => {
                            if let Some(old) = panel.related_selection.replace(selection) {
                                old.cancel();
                            }
                            panel.notice = Some(a.label(
                                "已按逐项选择授予关联资源读取权限。未勾选的同级文件未被授权；断开或到期立即撤销。",
                                "Granted per-file related resource access for approved items only. Declined siblings remain unauthorized; revoked on disconnect or expiry.",
                            ));
                        }
                        Err(_) => {
                            panel.notice = Some(a.label(
                                "无法核对关联资源版本或授权范围，已拒绝。",
                                "Could not verify related resource revisions or bounds. Denied.",
                            ));
                        }
                    }
                }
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
                        panel.disconnect_with_ui(cx);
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
                panel.disconnect_with_ui(cx);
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
                let review = if panel.auth_mode.requires_credentials() {
                    let user_field = panel.username.read(cx);
                    let pass_field = panel.password.read(cx);
                    if user_field.has_error() || pass_field.has_error() {
                        return;
                    }
                    if user_field.as_str().is_empty() {
                        panel.notice = Some(a.label(
                            "请填写用户名，或将身份验证切换为匿名只读。",
                            "Enter a username, or switch authentication mode to Anonymous.",
                        ));
                        panel.mount(window, cx);
                        return;
                    }
                    match panel
                        .auth_mode
                        .build_auth(user_field.as_str(), pass_field.as_str())
                    {
                        Ok(auth) => Review::with_auth(&draft.text, auth),
                        Err(_) => {
                            panel.notice = Some(a.label(
                                "用户名或密码格式无效（不能包含控制字符或换行，Basic 用户名不能含冒号）。",
                                "Invalid username or password (no control characters or newlines; Basic usernames cannot contain ':').",
                            ));
                            panel.mount(window, cx);
                            return;
                        }
                    }
                } else {
                    Review::new(&draft.text)
                };
                match review {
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
                    Ok(review) => {
                        panel.disconnect_with_ui(cx);
                        panel.direct_review = Some(review);
                    }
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
                self.approve_source_provider(window, cx);
                return;
            }
            Action::Back if panel.related_draft.is_some() => {
                panel.related_draft = None;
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
                    Target::Folder(folder) => load = Some((folder.clone(), FolderNav::Enter)),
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
                if let Some(item) = session.rows().get(index)
                    && std::path::Path::new(&item.name)
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("pptx"))
                {
                    panel.notice = Some(crate::ui::PPTX_DISABLED);
                    cx.notify();
                    return;
                }
                match session.open(index) {
                    Ok(file) => {
                        self.authorized_viewers(file.source, file.title, file.expires, window, cx);
                        return;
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
            Action::Refresh => {
                load = panel
                    .session
                    .as_ref()
                    .map(|s| (s.folder().clone(), FolderNav::Refresh));
            }
            Action::Up => {
                load = panel.session.as_ref().and_then(|s| {
                    let current = s.folder();
                    Some((
                        current.parent()?,
                        FolderNav::Up(current.url().as_str().to_owned()),
                    ))
                });
            }
        }
        if let Some((folder, nav)) = load {
            self.read_source(folder, nav, window, cx);
        } else {
            panel.mount(window, cx);
        }
    }

    pub(super) fn sources_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &self.sources else { return };
        let field = panel.field.read(cx);
        let username = panel.username.read(cx);
        let password = panel.password.read(cx);
        let key = &event.keystroke;
        if key.modifiers.control
            || key.modifiers.platform
            || key.modifiers.alt
            || (panel.editing() && field.draft.mark.is_some())
        {
            return;
        }
        let cred_fields = panel.editing() && panel.auth_mode.requires_credentials();
        let any_input_focused = field.focus.is_focused(window)
            || (cred_fields
                && (username.focus.is_focused(window) || password.focus.is_focused(window)));
        match key.key.as_str() {
            "tab" | "f6" => {
                let mut handles: Vec<&FocusHandle> = Vec::new();
                if panel.editing() {
                    handles.push(&field.focus);
                }
                for (action, handle) in panel.controls.iter() {
                    handles.push(handle);
                    if *action == Action::CycleAuthMode && cred_fields {
                        handles.push(&username.focus);
                        handles.push(&password.focus);
                    }
                }
                let n = handles.len();
                let next = handles
                    .iter()
                    .position(|h| h.is_focused(window))
                    .map_or(0, |i| (i + if key.modifiers.shift { n - 1 } else { 1 }) % n);
                let focus = handles[next].clone();
                window.focus(&focus, cx);
            }
            "escape" if !event.is_held => {
                #[cfg(feature = "devtools")]
                if let Some(save) = &panel.offline {
                    self.source_action(save.escape(), window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                    return;
                }
                let action = if let Some(browser) = &panel.archive {
                    Action::Archive(browser.escape())
                } else if panel.reading.is_some() || panel.direct_cancel.is_some() {
                    Action::CancelPlay
                } else if panel.save.is_some() {
                    Action::CancelSave
                } else if panel.review.is_some()
                    || panel.direct_review.is_some()
                    || panel.related_draft.is_some()
                    || panel.selected.is_some()
                {
                    Action::Back
                } else {
                    Action::Close
                };
                self.source_action(action, window, cx);
            }
            "enter" if panel.editing() && any_input_focused && !event.is_held => {
                self.source_action(
                    if panel.provider.is_some() {
                        Action::Check
                    } else {
                        Action::CheckDirectUrl
                    },
                    window,
                    cx,
                );
            }
            // GPUI sends focused button activation once, on key up.
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_plugin_host::ProfileMode;
    use std::time::Instant;
    use url::Url;

    #[test]
    fn nested_folder_navigation_restores_parent_page_and_focus_and_clamps_refresh() {
        let base = "https://127.0.0.1:18443/dav/";
        let mk_file = |name: String| Entry {
            target: Target::File {
                url: Url::parse(&format!("{base}{name}")).unwrap(),
                size: Some(4096),
                etag: Some("\"v1\"".into()),
            },
            name,
        };
        let rows: Vec<Entry> = (0..30)
            .map(|i| {
                if i == 21 {
                    let sub =
                        Folder::review(ProfileMode::Normal, &format!("{base}sub_21/")).unwrap();
                    Entry {
                        name: "sub_21".into(),
                        target: Target::Folder(sub),
                    }
                } else {
                    mk_file(format!("clip_{i:02}.mp4"))
                }
            })
            .collect();

        assert_eq!(resolve_folder_nav(&rows, 18, &FolderNav::Enter), (0, None));
        assert_eq!(
            resolve_folder_nav(&rows, 0, &FolderNav::Up(format!("{base}sub_21/"))),
            (18, Some(21))
        );
        assert_eq!(
            resolve_folder_nav(&rows, 12, &FolderNav::Up(format!("{base}deleted/"))),
            (0, None)
        );
        assert_eq!(
            resolve_folder_nav(&rows, 18, &FolderNav::Refresh),
            (18, None)
        );
        assert_eq!(
            resolve_folder_nav(&rows[..14], 18, &FolderNav::Refresh),
            (12, None)
        );
        assert_eq!(resolve_folder_nav(&[], 18, &FolderNav::Refresh), (0, None));
    }

    #[test]
    fn benchmark_50k_webdav_listing_offers_and_hls_segment_lookup() {
        use iris_app::resources::{
            hls::{MAX_VOD_BYTES, SplitTracks},
            strong_http_revision,
        };
        const N: usize = 50_000;
        let base = "http://127.0.0.1:18443/dav/";
        let mut session = Review::new("http://127.0.0.1:18443/dav")
            .unwrap()
            .approve(7)
            .unwrap();
        let folder = session.folder().clone();
        let seg_names: Vec<String> = (0..32)
            .map(|s| format!("{:064x}.ts", 0xABCD_0000usize + s))
            .collect();
        let (video_d, audio_d) = (format!("{:064x}.mp4", 1), format!("{:064x}.m4a", 2));
        let entries: Vec<Entry> = (0..N)
            .map(|i| {
                let name = if i == 0 {
                    video_d.clone()
                } else if i == N - 34 {
                    audio_d.clone()
                } else if i == N - 33 {
                    "cover_photo.jpg".into()
                } else if i >= N - 32 {
                    seg_names[i - (N - 32)].clone()
                } else if i % 5000 == 2500 {
                    format!("{:064x}.bin", i)
                } else {
                    format!("movie_{i:05}.mp4")
                };
                let url = Url::parse(&format!("{base}{name}")).unwrap();
                Entry {
                    name,
                    target: Target::File {
                        url,
                        size: Some(65_536),
                        etag: Some("\"v1\"".into()),
                    },
                }
            })
            .collect();
        session
            .receive(session::Listing(folder, entries, session.listing_id()))
            .unwrap();

        // BEFORE: naive O(N) per-row Split/Album/Related scans + O(M*N) 32-segment HLS scan.
        let t0 = Instant::now();
        let folder_url = session.folder().url().as_str();
        let split_size = |entry: &Entry, audio: bool| match &entry.target {
            Target::File {
                url,
                size: Some(sz),
                etag: Some(tag),
            } if strong_http_revision(tag)
                && url
                    .as_str()
                    .strip_prefix(folder_url)
                    .and_then(|l| SplitTracks::digest(l, audio))
                    .is_some() =>
            {
                Some(*sz)
            }
            _ => None,
        };
        let mut before_splits = 0usize;
        for row_idx in 0..120 {
            if let Some(vb) = split_size(&session.rows()[row_idx], false) {
                let hit = session
                    .rows()
                    .iter()
                    .any(|e| split_size(e, true).is_some_and(|ab| vb + ab <= MAX_VOD_BYTES as u64));
                before_splits += usize::from(hit);
            }
        }
        let before_album = session.rows().iter().any(|e| match &e.target {
            Target::File {
                url,
                size: Some(sz),
                etag: Some(tag),
            } => strong_http_revision(tag) && album::is_album_photo(url, *sz),
            _ => false,
        });
        let before_related = session
            .rows()
            .iter()
            .enumerate()
            .any(|(idx, e)| idx != 5 && sha256_stem(&e.name).is_some());
        let before_hls: Vec<usize> = seg_names
            .iter()
            .map(|seg| {
                let mut m =
                    session.rows().iter().enumerate().filter_map(|(idx, item)| {
                        match &item.target {
                            Target::File { url, .. }
                                if url.as_str().strip_prefix(folder_url) == Some(seg.as_str()) =>
                            {
                                Some(idx)
                            }
                            _ => None,
                        }
                    });
                m.next().filter(|_| m.next().is_none()).unwrap()
            })
            .collect();
        let before = t0.elapsed();

        // AFTER: O(1) ListingIndex checks for Split/Album/Related + O(1) per-segment HLS lookup.
        let t1 = Instant::now();
        let after_splits: usize = (0..120)
            .map(|i| usize::from(media::Split::has_offer(&session, i)))
            .sum();
        let after_album = Album::offered(&session);
        let after_related = RelatedDraft::has_offer(&session, 5);
        let after_hls: Vec<usize> = seg_names
            .iter()
            .map(|s| session.unique_leaf_row(s).unwrap())
            .collect();
        let after = t1.elapsed();

        assert_eq!((before_splits, after_splits), (1, 1));
        assert!(before_album && after_album && before_related && after_related);
        assert_eq!(before_hls, after_hls);
        let speedup = before.as_secs_f64() / after.as_secs_f64().max(1e-9);
        eprintln!(
            "[BENCH sources 50k offers+32-seg HLS] BEFORE={before:?} AFTER={after:?} SPEEDUP={speedup:.1}x"
        );
    }
}
