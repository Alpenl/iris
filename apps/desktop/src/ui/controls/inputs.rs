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
use gpui::{Context, Div, ExternalPaths, FocusHandle, Role, Task, Window, div, prelude::*, px};
use iris_app::{
    Action, LocalBatch, OpenIntent, OpenRequest, Phase, QueueAction,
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

fn single_viewer_review_path(batch: &LocalBatch) -> Option<&std::path::Path> {
    let [item] = batch.items() else {
        return None;
    };
    matches!(item.intent(), OpenIntent::Document | OpenIntent::Unknown)
        .then(|| item.path())
        .flatten()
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
    pub(in crate::ui) fn new(cx: &Context<Desktop>) -> Self {
        let tab = |index| cx.focus_handle().tab_index(index).tab_stop(true);
        Self {
            navigation: Navigation::default(),
            revision: 0,
            pending: None,
            checking: None,
            library_scan: None,
            resolving: None,
            previous: tab(8),
            next: tab(9),
            play: tab(10),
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

    // A row can still receive focus or an accessibility activation while a
    // new listing is being prepared. Retire those handles on publication.
    fn remount(&mut self, cx: &Context<Desktop>) {
        self.revision += 1;
        self.previous = cx.focus_handle().tab_index(8).tab_stop(true);
        self.next = cx.focus_handle().tab_index(9).tab_stop(true);
        self.play = cx.focus_handle().tab_index(10).tab_stop(true);
    }

    pub(in crate::ui) fn stop(&mut self) {
        self.request();
        self.checking = None;
        self.resolving = None;
    }

    pub(in crate::ui) fn clear_pending_resolution(&mut self) {
        self.resolving = None;
        self.checking = None;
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

    pub(in crate::ui) fn cancel_slide_resolution(&mut self) {
        self.resolving = None;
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
    pub(super) fn drop_files(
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
            // A single explicit document or extensionless/unknown file (such as
            // an extensionless `%PDF-` file) enters the unified viewer plugin
            // flow (preserving the explicit PPTX refusal). Folder listings and
            // mixed gestures wait for the user to select an individual row.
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
            self.can_review_viewers(cx),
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
        if let Some(item) = rows.batch.items().get(rows.row)
            && matches!(item.intent(), OpenIntent::Document | OpenIntent::Unknown)
            && let Some(path) = item.path()
        {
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
        if !self.player.awaiting_playlist(&request) || !self.library_available() {
            return;
        }
        self.inputs.request();
        self.inputs.navigation.detach_source();
        self.gallery.follow(None);
        self.queue_action(QueueAction::Resolve(request), window, cx);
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
            let result = crate::library::resolve_entry(&client, path.clone(), cancel).await;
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
                    view.stop_slideshow(window, cx);
                    return;
                }
                let index = match result {
                    Ok(Some((index, verified))) if verified == key => index,
                    error => {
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
                    request,
                    index.view(),
                    PlaylistGrant::Local(path),
                ) {
                    Ok(open) => {
                        view.slideshow_granted(open.id());
                        view.open_request(open, Some(key), explicit_user, window, cx);
                    }
                    Err(_) => {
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
        verified: Option<MediaKey>,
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
        self.transport_selected(id, explicit_user, cx);
        if verified.is_some() {
            self.begin_progress(request, verified, explicit_user, window, cx);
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
        let work = cx.background_executor().spawn(async move {
            let ready = startup::recheck_media(request.path());
            let track = if ready {
                companion.and_then(|s| s.read_for(request.path()))
            } else {
                None
            };
            (request, ready, track)
        });
        self.inputs.checking = Some(cx.spawn_in(window, async move |view, cx| {
            let (request, ready, track) = work.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if !view.player.is_current(id) {
                    return;
                }
                if ready {
                    view.subtitles.automatic = track;
                    view.begin_progress(request, None, explicit_user, window, cx);
                } else {
                    view.failed(id, window, cx);
                    view.message = Some("无法读取这项媒体，请重试或选择其他文件");
                }
            });
        }));
    }

    /// The bar holds decisions about the opened files. An item that simply
    /// plays needs none, as the title and the sidebar already name it.
    fn needs_input_bar(&self) -> bool {
        let rows = &self.inputs.navigation;
        let Some(item) = rows.batch.items().get(rows.row) else {
            return false;
        };
        item.intent() != OpenIntent::Play
            || rows.can_select(&self.player)
            || self.gallery.slideshow_active()
            || self.software_offer(rows.row).is_some()
            // The sidebar lists only media, so a mixed gesture reaches its
            // documents from here.
            || rows
                .batch
                .items()
                .iter()
                .any(|item| item.intent() == OpenIntent::Document)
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
            let text = a.label("可恢复画面，恢复后暂停", "Restore video and stay paused");
            (text.to_owned(), BadgeTone::Accent)
        } else if intent == OpenIntent::Unknown && viewers {
            let text = a.label("未知格式", "Unknown format");
            (text.to_owned(), BadgeTone::Muted)
        } else if retry {
            let text = a.label("打开失败", "Open failed");
            (text.to_owned(), BadgeTone::Accent)
        } else if intent == OpenIntent::Play && self.player.phase() == Phase::Opening {
            let text = a.label("正在打开", "Opening");
            (text.to_owned(), BadgeTone::Muted)
        } else if intent == OpenIntent::Unreadable {
            (destination(intent, a), BadgeTone::Danger)
        } else {
            (destination(intent, a), BadgeTone::Muted)
        })
    }

    /// Position, state and name of the current item among several. The bar
    /// announces it while mounted and the title does otherwise.
    fn input_label(&self, status: &str) -> String {
        let rows = &self.inputs.navigation;
        let items = rows.batch.items();
        let title = items
            .get(rows.row)
            .and_then(|item| item.path())
            .map(startup::file_title)
            .unwrap_or_default();
        format!("{}/{}  {}  {}", rows.row + 1, items.len(), status, title)
    }

    pub(in crate::ui) fn title_status(&self, a: Appearance) -> Option<String> {
        if self.needs_input_bar() || self.inputs.navigation.batch.items().len() < 2 {
            return None;
        }
        let (status, _) = self.input_state(a, false)?;
        Some(self.input_label(&status))
    }

    pub(super) fn input_bar(&self, cx: &Context<Self>) -> Option<Div> {
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let rows = &self.inputs.navigation;
        let row = rows.row;
        let revision = self.inputs.revision;
        let items = rows.batch.items();
        let item = items.get(row)?;
        let document = item.intent() == OpenIntent::Document;
        let pptx = document
            && item
                .path()
                .and_then(|path| path.extension())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("pptx"));
        let viewers = (item.intent() == OpenIntent::Unknown || (document && !pptx))
            && self.can_review_viewers(cx);
        let can_select = viewers || document || rows.can_select(&self.player);
        let retry = item.intent() == OpenIntent::Play && can_select;
        if !self.needs_input_bar() {
            return None;
        }
        let title = item.path().map(startup::file_title).unwrap_or_default();
        let recovery = self.software_offer(row);
        let (status, status_tone) = self.input_state(a, viewers)?;
        let label = self.input_label(&status);
        let bar = div()
            .h(px(BAR_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .px(px(10.))
            .gap(t.sp_2)
            .bg(t.surface)
            .border_b_1()
            .border_color(t.line)
            .child(
                div()
                    .id("input-status")
                    .role(Role::Status)
                    .accessibility_id("input-status")
                    .aria_label(label)
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap(px(6.))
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
                    ),
            );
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
                InputAction::Play => (
                    "input-play",
                    if viewers {
                        a.label("核对查看器", "Review viewers")
                    } else if document {
                        a.label("查看文档", "View document")
                    } else if retry {
                        a.label("重试", "Retry")
                    } else {
                        a.label("播放", "Play")
                    },
                    &self.inputs.play,
                    if retry || viewers || document {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Secondary
                    },
                    if retry {
                        Glyph::Refresh
                    } else if viewers || document {
                        Glyph::Preview
                    } else {
                        Glyph::Play
                    },
                ),
            };
            let icon_color = if variant == ButtonVariant::Primary {
                t.on_accent
            } else {
                t.text_dim
            };
            kit::style_button(
                command_button(id, text, focus, cx, move |view, window, cx| {
                    if !view.inputs.current(revision) || view.inputs.navigation.row != row {
                        return;
                    }
                    match action {
                        InputAction::Previous => view.step_input(false, window, cx),
                        InputAction::Next => view.step_input(true, window, cx),
                        InputAction::Play => view.play_input(window, cx),
                    }
                }),
                ButtonStyle::new(variant, ButtonSize::Xs),
                t,
            )
            .child(kit::icons::render(glyph, IconSize::Sm, icon_color, t))
            .child(text)
        };
        Some(
            bar.when(items.len() > 1, |bar| {
                bar.child(button(InputAction::Previous))
                    .child(button(InputAction::Next))
            })
            .when_some(recovery, |bar, (id, focus, label)| {
                let recovery = kit::style_button(
                    command_button(
                        "input-restore-video",
                        label.clone(),
                        focus,
                        cx,
                        move |view, window, cx| {
                            if view.inputs.current(revision) && view.inputs.navigation.row == row {
                                view.recover_video(id, row, window, cx);
                            }
                        },
                    ),
                    ButtonStyle::new(ButtonVariant::Primary, ButtonSize::Xs),
                    t,
                )
                .child(kit::icons::render(
                    Glyph::Restore,
                    IconSize::Sm,
                    t.on_accent,
                    t,
                ))
                .child(label);
                bar.child(recovery)
            })
            .when(can_select, |bar| bar.child(button(InputAction::Play))),
        )
    }
}

fn destination(intent: OpenIntent, a: Appearance) -> String {
    match intent {
        OpenIntent::Play => a.label("已选媒体", "Selected media"),
        OpenIntent::Media => a.label("待选媒体", "Media"),
        OpenIntent::Image => a.label("待选图片", "Image"),
        OpenIntent::Subtitle { media: None } => {
            a.label("字幕 · 未匹配唯一媒体", "Subtitle · No unique match")
        }
        OpenIntent::Subtitle { media: Some(row) } => {
            return format!(
                "{} {}{}",
                a.label("字幕 · 匹配第", "Subtitle · Matches item"),
                row + 1,
                a.label(" 项", "")
            );
        }
        OpenIntent::Document => a.label("文档", "Document"),
        OpenIntent::Package => a.label("插件包 · 未安装", "Plugin package · Not installed"),
        OpenIntent::Directory { truncated: true } => {
            a.label("文件夹 · 仅列出部分文件", "Folder · Partial listing")
        }
        OpenIntent::Directory { truncated: false } => {
            a.label("文件夹 · 仅当前层", "Folder · Current level only")
        }
        OpenIntent::Unknown => a.label("暂无可用查看器", "No viewer available"),
        OpenIntent::Unreadable => a.label(
            "无法读取，请选择本地文件",
            "Unreadable · Choose a local file",
        ),
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{library, profile::ProfileWorker};
    use iris_app::{Player, QueueStep, State};
    use iris_base::rt::CancelToken;
    use iris_data::ProfileMode;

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
                .resolve_playlist(first, index.view(), PlaylistGrant::Local(path))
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
                .resolve_playlist(next, index.view(), PlaylistGrant::Local(second))
                .unwrap();
            assert_eq!(rows.follow(&player, &open), Some(false));
            assert_eq!(rows.row, 2);
            assert!(player.observe(open.id(), State::default()));
            let Some(QueueAction::Resolve(next)) = player.step_queue(QueueStep::Next) else {
                panic!("the manual step must request its own grant")
            };
            let third = rows.granted_path(&player, &next, session).unwrap();
            assert_eq!(third, folder.join("c.mp4"));
            std::fs::write(&third, b"new version").unwrap();
            assert!(
                library::resolve_entry(&client, third, CancelToken::new())
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(player.awaiting_playlist(&next));
            assert!(player.is_current(open.id()));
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
        assert!(matches!(
            local_document_route(Path::new("book.pdf"), true, false),
            LocalDocumentRoute::Refused(msg) if msg.contains("安全模式")
        ));
        assert!(matches!(
            local_document_route(Path::new("book.pdf"), false, false),
            LocalDocumentRoute::Refused(msg) if msg.contains("已核验查看器")
        ));
    }

    #[test]
    fn direct_single_file_open_routes_extensionless_unknown_files_through_viewers() {
        use iris_app::LocalInput;
        use std::path::{Path, PathBuf};

        let pdf = LocalBatch::route([LocalInput::File(PathBuf::from("sample.pdf"))]);
        assert_eq!(pdf.items()[0].intent(), OpenIntent::Document);
        assert_eq!(
            single_viewer_review_path(&pdf),
            Some(Path::new("sample.pdf"))
        );

        let opaque = LocalBatch::route([LocalInput::File(PathBuf::from("opaque-pdf"))]);
        assert_eq!(opaque.items()[0].intent(), OpenIntent::Unknown);
        assert_eq!(
            single_viewer_review_path(&opaque),
            Some(Path::new("opaque-pdf"))
        );
        assert_eq!(
            local_document_route(Path::new("opaque-pdf"), false, true),
            LocalDocumentRoute::Viewers
        );
        assert!(matches!(
            local_document_route(Path::new("opaque-pdf"), true, false),
            LocalDocumentRoute::Refused(msg) if msg.contains("安全模式")
        ));
        assert!(matches!(
            local_document_route(Path::new("opaque-pdf"), false, false),
            LocalDocumentRoute::Refused(msg) if msg.contains("没有适用于此项的已核验查看器")
        ));

        let pptx = LocalBatch::route([LocalInput::File(PathBuf::from("slides.pptx"))]);
        assert_eq!(
            single_viewer_review_path(&pptx),
            Some(Path::new("slides.pptx"))
        );
        assert_eq!(
            local_document_route(Path::new("slides.pptx"), false, true),
            LocalDocumentRoute::PptxDisabled
        );

        let folder_listing = LocalBatch::route([
            LocalInput::Directory {
                path: PathBuf::from("dir"),
                truncated: false,
            },
            LocalInput::Listed(PathBuf::from("dir/opaque-pdf")),
        ]);
        assert_eq!(single_viewer_review_path(&folder_listing), None);

        let empty_folder = LocalBatch::route([LocalInput::Directory {
            path: PathBuf::from("dir"),
            truncated: false,
        }]);
        assert_eq!(single_viewer_review_path(&empty_folder), None);

        let multi = LocalBatch::route([
            LocalInput::File(PathBuf::from("opaque-pdf")),
            LocalInput::File(PathBuf::from("sample.pdf")),
        ]);
        assert_eq!(single_viewer_review_path(&multi), None);

        let media = LocalBatch::route([LocalInput::File(PathBuf::from("clip.mp4"))]);
        assert_eq!(single_viewer_review_path(&media), None);

        let package = LocalBatch::route([LocalInput::File(PathBuf::from("viewer.irisplugin"))]);
        assert_eq!(single_viewer_review_path(&package), None);
    }
}
