//! One transient selection per window. The request changes even if the
//! gesture doesn't start playback, independently of the player's LoadId.
use super::command_button;
use crate::{
    startup::{self, Selection},
    ui::{
        Desktop,
        kit::{
            self, Appearance, BadgeTone, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize,
        },
    },
};
use gpui::{Context, Div, ExternalPaths, FocusHandle, Role, Task, Window, prelude::*, px};
use iris_app::{
    Action, LocalBatch, LocalItem, OpenIntent, OpenRequest, Phase, QueueAction,
    playlist::{PlaylistGrant, PlaylistRequest, SourceBrowser, SourceRow},
    resume::{MediaKey, ProfileId},
};

mod navigation;
use navigation::Navigation;

const BAR_HEIGHT: f32 = 30.;

#[derive(Clone, Copy)]
enum InputAction {
    Previous,
    Next,
    Play,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LocalDocumentRoute {
    PptxDisabled,
    Viewers,
    Refused(&'static str),
}

fn needs_file_navigation(batch: &LocalBatch) -> bool {
    // The media list omits companions, opaque resources, packages and failed
    // selections. Keep them reachable after the first playable row opens.
    batch.items().iter().any(|item| {
        !item.intent().can_play() && item.intent() != OpenIntent::Directory { truncated: false }
    })
}

fn viewer_input(item: &LocalItem) -> Option<&std::path::Path> {
    match item.intent() {
        OpenIntent::Document | OpenIntent::Unknown | OpenIntent::Subtitle { .. } => item.path(),
        _ => None,
    }
}

fn single_viewer_review_path(batch: &LocalBatch) -> Option<&std::path::Path> {
    let [item] = batch.items() else {
        return None;
    };
    viewer_input(item)
}

fn local_document_route(
    path: &std::path::Path,
    safe: bool,
    can_review_viewers: bool,
) -> LocalDocumentRoute {
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pptx"))
    {
        LocalDocumentRoute::PptxDisabled
    } else if can_review_viewers {
        LocalDocumentRoute::Viewers
    } else if safe {
        LocalDocumentRoute::Refused("安全模式仅支持播放。插件与查看器已暂停，原件已保留。")
    } else {
        LocalDocumentRoute::Refused(
            "没有适用于此项的已核验查看器。可在普通窗口安装并核验查看器插件。",
        )
    }
}

pub(in crate::ui) struct Inputs {
    navigation: Navigation,
    revision: u64,
    pending: Option<Task<()>>,
    checking: Option<Task<()>>,
    pub(in crate::ui) library_scan: Option<crate::library::Request>,
    pub(in crate::ui) resolving: Option<crate::library::Request>,
    previous: FocusHandle,
    next: FocusHandle,
    play: FocusHandle,
}

fn photo_order(
    batch: &LocalBatch,
    player: &iris_app::Player,
    active: bool,
    offset: usize,
    anchor: usize,
) -> Vec<usize> {
    let order = || player.queue_order().map(|row| row + offset);
    let photo = |slot: &usize| {
        batch
            .items()
            .get(*slot)
            .and_then(|item| item.path())
            .is_some_and(|path| iris_app::file_intent(path) == OpenIntent::Image)
    };
    if active && order().any(|row| row == anchor) {
        order().filter(photo).collect()
    } else {
        batch
            .queue_members(anchor)
            .map(|(row, _)| row)
            .filter(photo)
            .collect()
    }
}

impl Inputs {
    fn tab_handles(cx: &Context<Desktop>) -> (FocusHandle, FocusHandle, FocusHandle) {
        let tab = |index| cx.focus_handle().tab_index(index).tab_stop(true);
        (tab(8), tab(9), tab(10))
    }

    pub(in crate::ui) fn new(cx: &Context<Desktop>) -> Self {
        let (previous, next, play) = Self::tab_handles(cx);
        Self {
            navigation: Navigation::default(),
            revision: 0,
            pending: None,
            checking: None,
            library_scan: None,
            resolving: None,
            previous,
            next,
            play,
        }
    }

    pub(in crate::ui) fn request(&mut self) -> u64 {
        self.library_scan = None;
        self.pending = None;
        self.revision += 1;
        self.revision
    }

    pub(in crate::ui) fn current(&self, request: u64) -> bool {
        self.revision == request
    }

    // While the plugin center scans the profile, a different drop, window
    // action or directory lookup may replace the original selection.
    pub(in crate::ui) fn archive_for_review(
        &self,
        revision: u64,
        row: usize,
    ) -> Option<&std::path::Path> {
        if !self.current(revision) || self.loading_inputs() {
            return None;
        }
        self.navigation.selected_archive(row)
    }

    // A row can still receive focus or an accessibility activation while a
    // new listing is being prepared. Retire those handles on publication.
    fn remount(&mut self, cx: &Context<Desktop>) {
        self.revision += 1;
        (self.previous, self.next, self.play) = Self::tab_handles(cx);
    }

    pub(in crate::ui) fn stop(&mut self) {
        self.request();
        self.checking = None;
        self.resolving = None;
        self.navigation.clear_pending();
    }

    pub(in crate::ui) fn clear_pending_resolution(&mut self) {
        self.resolving = None;
        self.checking = None;
        self.navigation.commit_detached();
    }

    pub(in crate::ui) fn gallery_batch(&self) -> &LocalBatch {
        &self.navigation.batch
    }

    pub(in crate::ui) fn gallery_target(&self, player: &iris_app::Player) -> Option<usize> {
        self.navigation.visible_target(player)
    }

    pub(in crate::ui) fn current_path(
        &self,
        player: &iris_app::Player,
    ) -> Option<&std::path::Path> {
        let slot = self.gallery_target(player)?;
        self.gallery_batch().items().get(slot)?.path()
    }

    pub(in crate::ui) fn gallery_photos(
        &self,
        player: &iris_app::Player,
        anchor: usize,
    ) -> Vec<usize> {
        let batch = self.gallery_batch();
        let active = self.gallery_target(player).is_some();
        let offset = usize::from(self.gallery_source().is_some());
        photo_order(batch, player, active, offset, anchor)
    }

    pub(in crate::ui) fn slide_revision(&self) -> u64 {
        self.revision
    }

    pub(in crate::ui) fn loading_inputs(&self) -> bool {
        self.pending.is_some() || self.library_scan.is_some()
    }

    pub(in crate::ui) fn slide_resolving(&self) -> bool {
        self.resolving.is_some()
    }

    pub(in crate::ui) fn gallery_source(&self) -> Option<&SourceBrowser> {
        self.navigation.source()
    }

    pub(in crate::ui) fn recovery_source(
        &self,
        session: u64,
        profile: ProfileId,
    ) -> Option<&SourceBrowser> {
        self.navigation.recovery_source(session, profile)
    }

    pub(in crate::ui) fn source_path(
        &self,
        session: u64,
        profile: ProfileId,
        source_row: usize,
    ) -> Option<&std::path::Path> {
        self.navigation.source_path(session, profile, source_row)
    }

    pub(super) fn focused(&self, window: &Window) -> bool {
        [&self.previous, &self.next, &self.play]
            .iter()
            .any(|h| h.is_focused(window))
    }
}

impl Desktop {
    pub(in crate::ui) fn drop_files(
        &mut self,
        files: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.subtitle_drop(files, window, cx) {
            return;
        }
        if !self.modal_open() && !self.choosing && !files.paths().is_empty() {
            self.prepare_inputs(Selection::Paths(files.paths().to_vec()), window, cx);
        }
    }

    pub(in crate::ui) fn prepare_inputs(
        &mut self,
        selection: Selection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.player.phase() == Phase::Closed {
            return;
        }
        self.stage_menu = None;
        self.preset_menu_open = false;
        self.stop_slideshow(window, cx);
        let request = self.inputs.request();
        let work = cx
            .background_executor()
            .spawn(async move { selection.prepare() });
        self.inputs.pending = Some(cx.spawn_in(window, async move |view, cx| {
            let batch = work.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if view.inputs.current(request) {
                    view.inputs.pending = None;
                    view.accept_inputs(batch, window, cx);
                }
            });
        }));
    }

    pub(crate) fn accept_inputs(
        &mut self,
        batch: LocalBatch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.player.phase() == Phase::Closed {
            return;
        }
        self.stage_menu = None;
        self.preset_menu_open = false;
        self.stop_slideshow(window, cx);
        self.gallery.replace_local(&batch, window, cx);
        self.gallery.refresh_slideshow_buttons(window, cx);
        let focused = self.inputs.focused(window);
        self.inputs.remount(cx);
        if batch.start_row().is_some() {
            self.checkpoint_progress(cx);
        }
        if let Some(request) = self.inputs.navigation.accept(batch, &mut self.player) {
            self.queue_action(QueueAction::Open(request), window, cx);
        } else {
            self.check_contributions(window, cx);
            if focused {
                window.focus(self.entry_focus(), cx);
            }
            // Review a single standalone resource. In a mixed selection the
            // user chooses each resource separately, even a matched subtitle.
            if let Some(path) = single_viewer_review_path(&self.inputs.navigation.batch) {
                self.review_local_document(path.to_owned(), window, cx);
            }
            cx.notify();
        }
    }

    fn review_local_document(
        &mut self,
        path: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match local_document_route(
            &path,
            self.mode == startup::Mode::Safe,
            self.can_review_plugins(),
        ) {
            LocalDocumentRoute::PptxDisabled => {
                self.message = Some(crate::ui::PPTX_DISABLED);
            }
            LocalDocumentRoute::Viewers => {
                self.local_viewers(path, self.inputs.revision, window, cx);
            }
            LocalDocumentRoute::Refused(reason) => {
                self.message = Some(reason);
            }
        }
    }

    pub(in crate::ui) fn accept_library(
        &mut self,
        imported: crate::library::GalleryBatch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(profile) = self.profile.as_ref().filter(|_| self.library_available()) else {
            return;
        };
        let session = profile.session_id();
        let profile = ProfileId(profile.profile_id());
        self.stage_menu = None;
        self.preset_menu_open = false;
        self.stop_slideshow(window, cx);
        let rows = &mut self.inputs.navigation;
        if !rows.accept_library(imported.batch, imported.keys, profile, session) {
            self.message = Some(self.appearance.label(
                "资料库内容已更改，请重新选择目录",
                "Library changed. Choose the folder again.",
            ));
            cx.notify();
            return;
        }
        if let Some(browser) = rows.source() {
            self.gallery
                .replace_source(&rows.batch, browser, session, imported.stamps, window, cx);
            self.gallery.refresh_slideshow_buttons(window, cx);
        }
        if self.inputs.focused(window) {
            window.focus(self.entry_focus(), cx);
        }
        self.inputs.remount(cx);
        self.check_contributions(window, cx);
        cx.notify();
    }

    pub(in crate::ui) fn open_gallery_row(
        &mut self,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open() || self.choosing || self.player.phase() == Phase::Closed {
            return;
        }
        let rows = &mut self.inputs.navigation;
        if rows.source().is_some()
            || !rows
                .batch
                .items()
                .get(row)
                .is_some_and(|i| i.intent().can_play())
        {
            return;
        }
        rows.row = row;
        self.play_input(window, cx);
    }

    pub(in crate::ui) fn open_source_row(
        &mut self,
        row: usize,
        selected: SourceRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open() || self.choosing || !self.library_available() {
            return;
        }
        let Some(client) = &self.profile else {
            return;
        };
        if client.profile_id() != selected.media().profile.0 {
            return;
        }
        if let Some(request) = self.inputs.navigation.select_source(
            &mut self.player,
            row,
            selected,
            client.session_id(),
        ) {
            self.inputs.request();
            self.queue_action(QueueAction::Resolve(request), window, cx);
        }
    }

    pub(super) fn step_input(&mut self, next: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open() || self.choosing {
            return;
        }
        let rows = &mut self.inputs.navigation;
        let count = rows.batch.items().len();
        if count < 2 {
            return;
        }
        rows.row = (rows.row + if next { 1 } else { count - 1 }) % count;
        if self.inputs.play.is_focused(window) {
            window.focus(&self.inputs.next, cx);
        }
        cx.notify();
    }

    fn play_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open() || self.choosing || self.player.phase() == Phase::Closed {
            return;
        }
        let rows = &self.inputs.navigation;
        if self.can_review_archive(cx) {
            self.begin_input_archive_review(self.inputs.revision, rows.row, window, cx);
            return;
        }
        if let Some(path) = rows.batch.items().get(rows.row).and_then(viewer_input) {
            self.review_local_document(path.to_owned(), window, cx);
            cx.notify();
            return;
        }
        if let Some(browser) = rows.source() {
            if let Some(selected) = rows.row.checked_sub(1).and_then(|i| browser.row(i)) {
                self.open_source_row(rows.row, selected, window, cx);
            }
            return;
        }
        if !rows.can_select(&self.player) {
            return;
        }
        self.checkpoint_progress(cx);
        if let Some(request) = self.inputs.navigation.select(&mut self.player) {
            self.inputs.request();
            self.queue_action(QueueAction::Open(request), window, cx);
        }
    }

    pub(in crate::ui) fn queue_action(
        &mut self,
        action: QueueAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dispatch_queue(action, true, window, cx);
    }

    pub(in crate::ui) fn dispatch_queue(
        &mut self,
        action: QueueAction,
        explicit_user: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let explicit_user = self.slideshow_dispatch(&action, explicit_user, window, cx);
        match action {
            QueueAction::Open(request) => {
                self.open_request(request, None, explicit_user, window, cx)
            }
            QueueAction::Resolve(request) => {
                self.resolve_source(request, explicit_user, window, cx)
            }
            QueueAction::Replay => self.perform(Action::Replay, cx),
        }
    }

    pub(in crate::ui) fn begin_named_request(
        &mut self,
        request: PlaylistRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.player.awaiting_playlist(&request) {
            return;
        }
        if !self.library_available() {
            self.reject_playlist_request(&request, window, cx);
            return;
        }
        self.inputs.request();
        self.inputs.navigation.stage_detach();
        self.queue_action(QueueAction::Resolve(request), window, cx);
    }

    fn defer_eof_if_ended(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.player.phase() == Phase::Ended
            && let Some(id) = self.command_owner()
        {
            // EOF may have arrived during the lookup or initiated it. Defer
            // so that consecutive inaccessible inserts cannot recurse here.
            cx.defer_in(window, move |view, window, cx| {
                if let Some(action) = view.player.advance_on_eof(id) {
                    view.dispatch_queue(action, false, window, cx);
                }
            });
        }
    }

    pub(in crate::ui) fn cancel_slide_resolution(&mut self) {
        self.inputs.resolving = None;
        if self.player.cancel_playlist() {
            self.inputs.navigation.clear_pending();
        }
    }

    pub(in crate::ui) fn cancel_pending_resolution(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.inputs.resolving = None;
        if self.player.cancel_playlist() {
            self.inputs.navigation.clear_pending();
            self.defer_eof_if_ended(window, cx);
        }
    }

    pub(in crate::ui) fn cancel_stale_playlist_resolution(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.inputs.resolving.is_some() && !self.player.waiting_playlist() {
            self.inputs.resolving = None;
            self.inputs.navigation.clear_pending();
            self.defer_eof_if_ended(window, cx);
        }
    }

    pub(in crate::ui) fn reject_playlist_request(
        &mut self,
        request: &PlaylistRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.player.reject_playlist(request) {
            self.inputs.navigation.clear_pending();
            self.defer_eof_if_ended(window, cx);
        }
    }

    fn resolve_source(
        &mut self,
        request: PlaylistRequest,
        explicit_user: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.player.awaiting_playlist(&request) {
            return;
        }
        self.inputs.resolving = None;
        let key = request.media();
        let Some(client) = self
            .profile
            .clone()
            .filter(|p| self.library_available() && p.profile_id() == key.profile.0)
        else {
            self.reject_playlist_request(&request, window, cx);
            self.message = Some(self.appearance.label(
                "当前资料无法访问此媒体",
                "This profile cannot access this media.",
            ));
            cx.notify();
            return;
        };
        let session = client.session_id();
        if let Some(entry) = self
            .remote_queue
            .lookup((client.profile_id(), session), key)
        {
            self.resolve_remote_queue(request, entry, explicit_user, window, cx);
            return;
        }
        let Some(path) = self
            .inputs
            .navigation
            .granted_path(&self.player, &request, session)
            .or_else(|| self.gallery.playlist_path(key, session))
        else {
            self.reject_playlist_request(&request, window, cx);
            self.message = Some(self.appearance.label(
                "请重新选择媒体并授予访问权限",
                "Select the media again to grant access.",
            ));
            cx.notify();
            return;
        };
        let grant = crate::library::Request::default();
        let token = grant.token();
        let cancel = token.clone();
        self.inputs.resolving = Some(grant);
        self.message = Some(
            self.appearance
                .label("正在核对媒体授权…", "Checking media access…"),
        );
        cx.notify();
        let work = cx.background_executor().spawn(async move {
            let result = crate::library::resolve_file(&client, path.clone(), cancel).await;
            (path, result)
        });
        cx.spawn_in(window, async move |view, cx| {
            let (path, result) = work.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if !view
                    .inputs
                    .resolving
                    .as_ref()
                    .is_some_and(|g| g.owns(&token))
                {
                    view.reject_playlist_request(&request, window, cx);
                    return;
                }
                view.inputs.resolving = None;
                if !view.player.awaiting_playlist(&request)
                    || !view.slideshow_resolver_live(window)
                    || !view.library_available()
                    || !view.profile.as_ref().is_some_and(|p| {
                        p.session_id() == session && p.profile_id() == key.profile.0
                    })
                {
                    view.reject_playlist_request(&request, window, cx);
                    view.stop_slideshow(window, cx);
                    return;
                }
                let (index, stamp) = match result {
                    Ok(Some((index, verified, stamp))) if verified == key => (index, stamp),
                    error => {
                        view.reject_playlist_request(&request, window, cx);
                        view.stop_slideshow(window, cx);
                        view.message = Some(match error {
                            Err(issue) => issue.message(view.appearance.english()),
                            Ok(_) => view.appearance.label(
                                "媒体已更改或不可用，请重新选择",
                                "Media changed or unavailable. Select it again.",
                            ),
                        });
                        cx.notify();
                        return;
                    }
                };
                view.checkpoint_progress(cx);
                match view.player.resolve_playlist(
                    &request,
                    index.view(),
                    PlaylistGrant::Local(path),
                ) {
                    Ok(open) => {
                        view.slideshow_granted(open.id());
                        view.open_request(open, Some((key, stamp)), explicit_user, window, cx);
                    }
                    Err(_) => {
                        view.reject_playlist_request(&request, window, cx);
                        view.stop_slideshow(window, cx);
                        view.message = Some(view.appearance.label(
                            "列表或媒体已更改，请重新选择",
                            "Playlist or media changed. Select again.",
                        ));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn open_request(
        &mut self,
        request: OpenRequest,
        verified: Option<(MediaKey, iris_base::fs_util::FileStamp)>,
        explicit_user: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(same_album) = self.inputs.navigation.follow(&self.player, &request) else {
            return;
        };
        self.inputs.resolving = None;
        self.inputs.checking = None;
        self.gallery
            .follow(self.inputs.navigation.visible_target(&self.player));
        let id = request.id();
        // The player has already moved to a new generation. Never leave the
        // previous worker audible or its frame visible while a file check waits.
        self.prepare_request(&request, same_album, window, cx);
        if self.inputs.focused(window) && !self.needs_input_bar() {
            window.focus(self.entry_focus(), cx);
        }
        self.transport_selected(&request, explicit_user, cx);
        if let Some((key, stamp)) = verified {
            self.begin_progress(request, Some((key, Some(stamp))), explicit_user, window, cx);
            return;
        }

        let batch = &self.inputs.navigation.batch;
        let companion = if self.player.follows_batch(batch) {
            Selection::sidecar(batch)
        } else {
            None
        };

        // A newer folder inspection must not cancel the active load. Conversely,
        // an EOF must not discard a pending drop or file picker result.
        let note = self.note_source(id);
        let work = cx.background_executor().spawn(async move {
            let ready = match &note {
                Some(source) => source.matches(request.path()),
                None => startup::recheck_media(request.path()),
            };
            let track = if ready {
                companion.and_then(|s| s.read_for(request.path()))
            } else {
                None
            };
            (request, ready, track, note)
        });
        self.inputs.checking = Some(cx.spawn_in(window, async move |view, cx| {
            let (request, ready, track, note) = work.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if !view.player.is_current(id) {
                    return;
                }
                if ready && note == view.note_source(id) {
                    view.subtitles.automatic = track;
                    let verified = note.map(|source| (source.key, Some(source.stamp)));
                    view.begin_progress(request, verified, explicit_user, window, cx);
                } else {
                    view.failed(id, window, cx);
                    view.message = Some(if note.is_some() {
                        view.appearance.label(
                            "媒体已更改或不可用，请重新选择",
                            "Media changed or unavailable. Select it again.",
                        )
                    } else {
                        view.appearance.label(
                            "无法读取这项媒体，请重试或选择其他文件",
                            "Could not read this media. Retry or choose another file.",
                        )
                    });
                }
            });
        }));
    }

    /// The bar holds decisions about the opened files. An item that simply
    /// plays needs none, as the title and the column already name it.
    fn needs_input_bar(&self) -> bool {
        let rows = &self.inputs.navigation;
        let Some(item) = rows.batch.items().get(rows.row) else {
            return false;
        };
        item.intent() != OpenIntent::Play
            || rows.can_select(&self.player)
            || self.gallery.slideshow_active()
            || self.software_offer(rows.row).is_some()
            || needs_file_navigation(&rows.batch)
    }

    /// Vertical space the bar takes from the stage.
    pub(in crate::ui) fn input_bar_height(&self) -> f32 {
        if self.needs_input_bar() {
            BAR_HEIGHT
        } else {
            0.
        }
    }

    fn input_state(&self, a: Appearance, viewers: bool) -> Option<(String, BadgeTone)> {
        let rows = &self.inputs.navigation;
        let item = rows.batch.items().get(rows.row)?;
        let intent = item.intent();
        let retry = intent == OpenIntent::Play && rows.can_select(&self.player);
        Some(if self.software_offer(rows.row).is_some() {
            (
                a.label("可恢复画面，恢复后暂停", "Restore video and stay paused")
                    .into(),
                BadgeTone::Accent,
            )
        } else if intent == OpenIntent::Unknown && viewers {
            (
                a.label("未知格式", "Unknown format").into(),
                BadgeTone::Muted,
            )
        } else if retry {
            (a.label("打开失败", "Open failed").into(), BadgeTone::Accent)
        } else if intent == OpenIntent::Play && self.player.phase() == Phase::Opening {
            (a.label("正在打开", "Opening").into(), BadgeTone::Muted)
        } else if intent == OpenIntent::Unreadable {
            (destination(intent, a), BadgeTone::Danger)
        } else {
            (destination(intent, a), BadgeTone::Muted)
        })
    }

    fn input_label(&self, status: &str) -> String {
        let rows = &self.inputs.navigation;
        let items = rows.batch.items();
        let title = items
            .get(rows.row)
            .and_then(|i| i.path())
            .map(startup::file_title)
            .unwrap_or_default();
        format!("{}/{}  {}  {}", rows.row + 1, items.len(), status, title)
    }

    pub(in crate::ui) fn title_status(&self, a: Appearance) -> Option<String> {
        if self.needs_input_bar() || self.inputs.navigation.batch.items().len() < 2 {
            return None;
        }
        Some(self.input_label(&self.input_state(a, false)?.0))
    }

    fn can_review_archive(&self, _cx: &Context<Self>) -> bool {
        #[cfg(feature = "devtools")]
        if self.is_dev_profile(_cx) {
            return false;
        }
        self.can_review_plugins()
            && self
                .inputs
                .archive_for_review(self.inputs.revision, self.inputs.navigation.row)
                .is_some()
    }

    pub(in crate::ui) fn input_bar(&self, cx: &Context<Self>) -> Option<Div> {
        if !self.needs_input_bar() {
            return None;
        }
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let rows = &self.inputs.navigation;
        let (row, revision, items) = (rows.row, self.inputs.revision, rows.batch.items());
        let item = items.get(row)?;
        let document = item.intent() == OpenIntent::Document;
        let pptx = document
            && item
                .path()
                .and_then(|p| p.extension())
                .is_some_and(|e| e.eq_ignore_ascii_case("pptx"));
        let viewers = viewer_input(item).is_some() && !pptx && self.can_review_plugins();
        let package = self.can_review_archive(cx);
        let can_select = package || viewers || document || rows.can_select(&self.player);
        let retry = item.intent() == OpenIntent::Play && can_select;
        let title = item.path().map(startup::file_title).unwrap_or_default();
        let recovery = self.software_offer(row);
        let (status, status_tone) = self.input_state(a, viewers)?;
        let label = self.input_label(&status);
        let status_row = kit::hstack(6.)
            .id("input-status")
            .role(Role::Status)
            .accessibility_id("input-status")
            .aria_label(label)
            .min_w_0()
            .flex_1()
            .overflow_hidden()
            .child(kit::badge(
                format!("{}/{}", row + 1, items.len()),
                BadgeTone::Neutral,
                t,
            ))
            .child(kit::badge(status, status_tone, t))
            .child(
                kit::ellipsis_text(title)
                    .flex_1()
                    .text_size(t.text_sm)
                    .text_color(t.text),
            );
        let bar = kit::hstack(f32::from(t.sp_2))
            .h(px(BAR_HEIGHT))
            .flex_none()
            .px(px(10.))
            .bg(t.surface)
            .border_b_1()
            .border_color(t.line)
            .child(status_row);
        if let Some(controls) = self.slideshow_controls(cx) {
            return Some(bar.child(controls));
        }
        let button = |action| {
            let (id, text, focus, variant, glyph) = match action {
                InputAction::Previous => (
                    "input-previous",
                    a.label("上一项", "Previous"),
                    &self.inputs.previous,
                    ButtonVariant::Ghost,
                    Glyph::Prev,
                ),
                InputAction::Next => (
                    "input-next",
                    a.label("下一项", "Next"),
                    &self.inputs.next,
                    ButtonVariant::Ghost,
                    Glyph::Next,
                ),
                InputAction::Play => {
                    let (text, glyph) = if package {
                        (a.label("核验插件包", "Review package"), Glyph::Preview)
                    } else if viewers {
                        (a.label("核对查看器", "Review viewers"), Glyph::Preview)
                    } else if document {
                        (a.label("查看文档", "View document"), Glyph::Preview)
                    } else if retry {
                        (a.label("重试", "Retry"), Glyph::Refresh)
                    } else {
                        (a.label("播放", "Play"), Glyph::Play)
                    };
                    let v = if retry || viewers || document || package {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Secondary
                    };
                    ("input-play", text, &self.inputs.play, v, glyph)
                }
            };
            let fg = if variant == ButtonVariant::Primary {
                t.on_accent
            } else {
                t.text_dim
            };
            let btn = command_button(id, text, focus, cx, move |view, window, cx| {
                if view.inputs.current(revision) && view.inputs.navigation.row == row {
                    match action {
                        InputAction::Previous => view.step_input(false, window, cx),
                        InputAction::Next => view.step_input(true, window, cx),
                        InputAction::Play => view.play_input(window, cx),
                    }
                }
            });
            kit::style_button(btn, ButtonStyle::new(variant, ButtonSize::Xs), t)
                .child(kit::icons::render(glyph, IconSize::Sm, fg, t))
                .child(text)
        };
        Some(
            bar.when(items.len() > 1, |b| {
                b.child(button(InputAction::Previous))
                    .child(button(InputAction::Next))
            })
            .when_some(recovery, |b, (id, focus, label)| {
                let btn = command_button(
                    "input-restore-video",
                    label.clone(),
                    focus,
                    cx,
                    move |v, w, cx| {
                        if v.inputs.current(revision) && v.inputs.navigation.row == row {
                            v.recover_video(id, row, w, cx);
                        }
                    },
                );
                b.child(
                    kit::style_button(
                        btn,
                        ButtonStyle::new(ButtonVariant::Primary, ButtonSize::Xs),
                        t,
                    )
                    .child(kit::icons::render(
                        Glyph::Restore,
                        IconSize::Sm,
                        t.on_accent,
                        t,
                    ))
                    .child(label),
                )
            })
            .when(can_select, |b| b.child(button(InputAction::Play))),
        )
    }
}

fn destination(intent: OpenIntent, a: Appearance) -> String {
    let (zh, en) = match intent {
        OpenIntent::Play => ("已选媒体", "Selected media"),
        OpenIntent::Media => ("待选媒体", "Media"),
        OpenIntent::Image => ("待选图片", "Image"),
        OpenIntent::Subtitle { media: None } => {
            ("字幕 · 未匹配唯一媒体", "Subtitle · No unique match")
        }
        OpenIntent::Subtitle { media: Some(row) } => {
            return format!(
                "{} {}{}",
                a.label("字幕 · 匹配第", "Subtitle · Matches item"),
                row + 1,
                a.label(" 项", "")
            );
        }
        OpenIntent::Document => ("文档", "Document"),
        OpenIntent::Package => ("插件包", "Plugin package"),
        OpenIntent::Directory { truncated: true } => {
            ("文件夹 · 仅列出部分文件", "Folder · Partial listing")
        }
        OpenIntent::Directory { truncated: false } => {
            ("文件夹 · 仅当前层", "Folder · Current level only")
        }
        OpenIntent::Unknown => ("暂无可用查看器", "No viewer available"),
        OpenIntent::Unreadable => (
            "无法读取，请选择本地文件",
            "Unreadable · Choose a local file",
        ),
    };
    a.label(zh, en).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{library, profile::ProfileWorker};
    use iris_app::{Player, QueueStep, State};
    use iris_base::rt::CancelToken;
    use iris_data::ProfileMode;

    #[test]
    fn mixed_open_keeps_every_non_media_decision_reachable_from_playback() {
        use iris_app::LocalInput::{Directory, File, Listed, Unreadable};
        let clip = || File("clip.mkv".into());
        for other in [
            File("clip.srt".into()),
            File("book.pdf".into()),
            File("no-extension".into()),
            File("addon.irisplugin".into()),
            Unreadable,
            Directory {
                path: "dir".into(),
                truncated: true,
            },
        ] {
            let batch = LocalBatch::route([other, clip(), File("track.mp3".into())]);
            assert_eq!(batch.start_row(), Some(1));
            assert!(
                needs_file_navigation(&batch),
                "{:?}",
                batch.items()[0].intent()
            );
            assert!(single_viewer_review_path(&batch).is_none());
        }
        let clean = LocalBatch::route([clip(), File("cover.png".into())]);
        assert!(!needs_file_navigation(&clean));
        let folder = LocalBatch::route([
            Directory {
                path: "dir".into(),
                truncated: false,
            },
            Listed("dir/clip.mkv".into()),
        ]);
        assert!(!needs_file_navigation(&folder));
    }

    #[test]
    fn archive_review_cannot_follow_a_changed_selection_or_a_playback_item() {
        use iris_app::LocalInput::File;
        use std::path::Path;

        let batch = LocalBatch::route([
            File("one.irisplugin".into()),
            File("clip.mkv".into()),
            File("two.irisplugin".into()),
        ]);
        let mut rows = Navigation::default();
        rows.accept(batch, &mut Player::default()).unwrap();
        assert_eq!(rows.row, 1);
        assert_eq!(rows.selected_archive(1), None);
        assert_eq!(rows.selected_archive(0), None);
        rows.row = 0;
        assert_eq!(rows.selected_archive(0), Some(Path::new("one.irisplugin")));
        rows.row = 2;
        assert_eq!(rows.selected_archive(0), None);
        assert_eq!(rows.selected_archive(2), Some(Path::new("two.irisplugin")));
    }

    #[test]
    fn standalone_subtitles_offer_a_viewer_without_becoming_media() {
        use iris_app::LocalInput::File;
        let batch = LocalBatch::route([File("notes.srt".into())]);
        assert_eq!(batch.start_row(), None);
        assert_eq!(
            single_viewer_review_path(&batch),
            Some(std::path::Path::new("notes.srt"))
        );
    }

    #[test]
    fn slideshow_uses_the_bound_order_and_skips_video_without_collapsing_duplicate_photos() {
        use iris_app::LocalInput::{File, Listed};
        let batch = LocalBatch::route([
            File("a.png".into()),
            File("clip.mp4".into()),
            Listed("gallery/first.png".into()),
            File("a.png".into()),
            Listed("gallery/second.gif".into()),
            File("other.webp".into()),
        ]);
        let mut player = Player::default();
        let request = player.open_batch(&batch, 3).unwrap();
        assert!(player.observe(
            request.id(),
            State {
                still_image: true,
                ..State::default()
            }
        ));
        assert!(player.follows_batch(&batch));
        let order = photo_order(&batch, &player, true, 0, 3);
        assert_eq!(order, [0, 3, 5]);
        assert_eq!(photo_order(&batch, &player, true, 0, 2), [2, 4]);
        assert_eq!(photo_order(&batch, &player, false, 0, 2), [2, 4]);
        assert_eq!(photo_order(&batch, &player, false, 0, 0), [0, 3, 5]);
    }

    #[test]
    fn subtitle_status_names_the_same_one_based_item_in_both_languages() {
        let appearance = Appearance::default();
        let matched = OpenIntent::Subtitle { media: Some(2) };
        assert_eq!(destination(matched, appearance), "字幕 · 匹配第 3 项");
        let appearance = appearance.with_english(true);
        assert_eq!(
            destination(matched, appearance),
            "Subtitle · Matches item 3"
        );
    }

    #[test]
    fn import_checks_the_clicked_file_and_rejects_a_replaced_successor() {
        let profile = tempfile::tempdir().unwrap();
        let files = tempfile::tempdir().unwrap();
        let folder = files.path().canonicalize().unwrap();
        std::fs::write(folder.join("a.mp4"), b"first").unwrap();
        std::fs::write(folder.join("b.mp4"), b"second").unwrap();
        std::fs::write(folder.join("c.mp4"), b"third").unwrap();
        futures::executor::block_on(async {
            let worker =
                ProfileWorker::start(profile.path().canonicalize().unwrap(), ProfileMode::Normal)
                    .await
                    .unwrap();
            let client = worker.client();
            let session = client.session_id();
            let (batch, keys) = library::prepare(&client, folder.clone(), CancelToken::new())
                .await
                .unwrap()
                .publish(&client)
                .await
                .unwrap();
            let mut rows = Navigation::default();
            let mut player = Player::default();
            assert!(rows.accept_library(batch, keys, ProfileId(client.profile_id()), session));
            assert_eq!(player.phase(), Phase::Empty);
            let selected = rows.source().unwrap().row(0).unwrap();
            let first = rows
                .select_source(&mut player, 1, selected, session)
                .unwrap();
            let path = rows.granted_path(&player, &first, session).unwrap();
            let (index, key) = library::resolve_entry(&client, path.clone(), CancelToken::new())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(key, first.media());
            let open = player
                .resolve_playlist(&first, index.view(), PlaylistGrant::Local(path))
                .unwrap();
            assert_eq!(open.path(), folder.join("a.mp4"));
            assert_eq!(rows.follow(&player, &open), Some(false));
            assert!(player.observe(open.id(), State::default()));
            assert!(player.observe(
                open.id(),
                State {
                    ended: true,
                    ..State::default()
                }
            ));
            let Some(QueueAction::Resolve(next)) = player.advance_on_eof(open.id()) else {
                panic!("the second item must not reuse the first grant")
            };
            let second = rows.granted_path(&player, &next, session).unwrap();
            assert_eq!(second, folder.join("b.mp4"));
            let (index, key) = library::resolve_entry(&client, second.clone(), CancelToken::new())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(key, next.media());
            let open = player
                .resolve_playlist(&next, index.view(), PlaylistGrant::Local(second))
                .unwrap();
            assert_eq!(rows.follow(&player, &open), Some(false));
            assert_eq!(rows.row, 2);
            assert!(player.observe(open.id(), State::default()));
            let Some(QueueAction::Resolve(next)) = player.step_queue(QueueStep::Next) else {
                panic!("the manual step must request its own grant")
            };
            let third = rows.granted_path(&player, &next, session).unwrap();
            assert_eq!(third, folder.join("c.mp4"));
            // The same library item can also be queued as a temporary
            // insert. Only that request should be withdrawn on failure.
            let mut local = Player::default();
            let batch = LocalBatch::route([
                iris_app::LocalInput::File(folder.join("a.mp4")),
                iris_app::LocalInput::File(folder.join("b.mp4")),
            ]);
            let active = local.open_batch(&batch, 0).unwrap().id();
            assert!(local.observe(active, State::default()));
            local
                .play_next(active, key.profile, &[next.media()])
                .unwrap();
            let Some(QueueAction::Resolve(insert)) = local.step_queue(QueueStep::Next) else {
                panic!("expected a temporary grant");
            };
            std::fs::write(&third, b"new version").unwrap();
            assert!(
                library::resolve_entry(&client, third, CancelToken::new())
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(local.reject_playlist(&insert));
            assert!(local.is_current(active));
            local.play_next(active, key.profile, &[key]).unwrap();
            assert!(player.reject_playlist(&next));
            assert!(!player.awaiting_playlist(&next));
            assert!(!player.waiting_playlist());
            assert!(player.is_current(open.id()));
            assert_eq!(player.queue_row(), Some(1));
            assert_eq!(player.queue_target(), Some(1));
            player.play_next(open.id(), key.profile, &[key]).unwrap();
            assert_eq!(rows.batch.start_row(), Some(2));
            worker.shutdown().unwrap();
        });
    }

    #[test]
    fn local_documents_route_pdfs_through_viewers_and_preserve_pptx_refusal() {
        use std::path::Path;
        for (safe, viewers) in [(false, true), (false, false), (true, false)] {
            assert_eq!(
                local_document_route(Path::new("deck.PpTx"), safe, viewers),
                LocalDocumentRoute::PptxDisabled
            );
        }
        assert_eq!(
            local_document_route(Path::new("book.PDF"), false, true),
            LocalDocumentRoute::Viewers
        );
        assert_eq!(
            local_document_route(Path::new("notes.md"), false, true),
            LocalDocumentRoute::Viewers
        );
        assert!(
            matches!(local_document_route(Path::new("book.pdf"), true, false), LocalDocumentRoute::Refused(m) if m.contains("安全模式"))
        );
        assert!(
            matches!(local_document_route(Path::new("book.pdf"), false, false), LocalDocumentRoute::Refused(m) if m.contains("已核验查看器"))
        );
    }

    #[test]
    fn direct_single_file_open_routes_extensionless_unknown_files_through_viewers() {
        use iris_app::LocalInput::{Directory, File, Listed};
        use std::path::{Path, PathBuf};
        let single = |name: &str| LocalBatch::route([File(PathBuf::from(name))]);

        let pdf = single("sample.pdf");
        assert_eq!(pdf.items()[0].intent(), OpenIntent::Document);
        assert_eq!(
            single_viewer_review_path(&pdf),
            Some(Path::new("sample.pdf"))
        );

        let opaque = single("opaque-pdf");
        assert_eq!(opaque.items()[0].intent(), OpenIntent::Unknown);
        assert_eq!(
            single_viewer_review_path(&opaque),
            Some(Path::new("opaque-pdf"))
        );
        assert_eq!(
            local_document_route(Path::new("opaque-pdf"), false, true),
            LocalDocumentRoute::Viewers
        );
        assert!(
            matches!(local_document_route(Path::new("opaque-pdf"), true, false), LocalDocumentRoute::Refused(m) if m.contains("安全模式"))
        );
        assert!(
            matches!(local_document_route(Path::new("opaque-pdf"), false, false), LocalDocumentRoute::Refused(m) if m.contains("没有适用于此项的已核验查看器"))
        );

        let pptx = single("slides.pptx");
        assert_eq!(
            single_viewer_review_path(&pptx),
            Some(Path::new("slides.pptx"))
        );
        assert_eq!(
            local_document_route(Path::new("slides.pptx"), false, true),
            LocalDocumentRoute::PptxDisabled
        );

        let dir_item = || Directory {
            path: PathBuf::from("dir"),
            truncated: false,
        };
        for batch in [
            LocalBatch::route([dir_item(), Listed(PathBuf::from("dir/opaque-pdf"))]),
            LocalBatch::route([dir_item()]),
            LocalBatch::route([File("opaque-pdf".into()), File("sample.pdf".into())]),
            single("clip.mp4"),
            single("viewer.irisplugin"),
        ] {
            assert_eq!(single_viewer_review_path(&batch), None);
        }
    }

    #[test]
    fn ir036_stale_resolving_token_rejection_rearms_deferred_eof_advancement() {
        use iris_app::{
            LocalInput, Phase, Player, QueueAction, QueueStep, State,
            resume::{ContentId, ContentRevision, MediaKey, ProfileId},
        };
        use std::path::PathBuf;

        let batch = LocalBatch::route([
            LocalInput::File(PathBuf::from("/tmp/ir036-a.mp4")),
            LocalInput::File(PathBuf::from("/tmp/ir036-b.mp4")),
        ]);
        let mut player = Player::default();
        let active = player.open_batch(&batch, 0).unwrap().id();
        assert!(player.observe(active, State::default()));

        let insert_key = MediaKey {
            profile: ProfileId(1),
            content: ContentId(7),
            revision: ContentRevision(9),
        };
        player
            .play_next(active, insert_key.profile, &[insert_key])
            .unwrap();

        // Reach EOF -> advance_on_eof stages the queued play_next insert request.
        assert!(player.observe(
            active,
            State {
                ended: true,
                ..State::default()
            }
        ));
        assert_eq!(player.phase(), Phase::Ended);
        let Some(QueueAction::Resolve(insert_req)) = player.advance_on_eof(active) else {
            panic!("EOF must stage queued play_next insert");
        };
        assert!(player.waiting_playlist());
        // Simulate inputs.resolving being replaced/cleared without opening a new load:
        // stale-token path calls reject_playlist_request -> player.reject_playlist(&req)
        // followed by defer_eof_if_ended -> player.advance_on_eof(active).
        let original = crate::library::Request::default();
        let original_token = original.token();
        let mut resolving = Some(original);
        assert!(resolving.as_ref().is_some_and(|g| g.owns(&original_token)));
        resolving = Some(crate::library::Request::default());
        assert!(!resolving.as_ref().is_some_and(|g| g.owns(&original_token)));
        assert!(player.reject_playlist(&insert_req));
        assert!(!player.waiting_playlist());
        // Deferred EOF auto-advance must now proceed to row 1 instead of stalling at EOF.
        let Some(QueueAction::Open(next)) = player.advance_on_eof(active) else {
            panic!("IR-036: rejecting stale-token insert must allow EOF to advance to next row");
        };
        assert_eq!(next.path(), PathBuf::from("/tmp/ir036-b.mp4"));
        // Normal control: once a new load started, rejecting an older stale request is a no-op.
        assert!(player.observe(next.id(), State::default()));
        assert!(!player.reject_playlist(&insert_req));
        assert!(player.can_step_queue(QueueStep::Previous));
    }
}
