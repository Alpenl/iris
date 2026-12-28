//! Multi-window lifecycle: launch preparation, window creation, auxiliary windows,
//! open-request routing, close cleanup, and idempotent application shutdown.

use crate::ui::strings::feedback;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    AnyWindowHandle, App, AppContext as _, BackgroundExecutor, Bounds, DisplayId, Pixels, Task,
    TitlebarOptions, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowOptions,
    point, px, size,
};
use iris_api::v2::Id as WorkbenchId;
use iris_api::workbench_view::WORKBENCH_MAX_AUXILIARY_WINDOWS;
use iris_app::{
    OpenBatchPlan, OpenBatchTarget, OpenMediaBatchAction, OpenOrigin, OpenRouteDecision,
    StartupWorkbench, WindowOccupancy, classify_open_paths, plan_open_paths, route_open_request,
};
use iris_core::archive::ArchiveDirectory;
use iris_core::catalog::LocalDirectory;
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::player::{self, Session};
use iris_core::safe_mode::current_unix_ms;

use super::placement::{
    WORKBENCH_MIN_SIZE, cascade_window_bounds, clamp_auxiliary_window_bounds,
    resolve_window_placement, usable_display,
};
use super::{ManagedWindow, WindowManager};
use crate::platform;
use crate::theme::ThemeTokens;
use crate::ui::native_photo::{DecodeScope, Decoded, LaunchDecode, PhotoRequest};
use crate::ui::presenter_control::{
    PRESENTER_DEFAULT_H, PRESENTER_DEFAULT_W, PRESENTER_MIN_H, PRESENTER_MIN_W,
    PresenterControlWindow, clamp_presenter_window_bounds,
};
use crate::ui::state::is_normal_window;
use crate::ui::{IrisWindow, WindowInitSpec, WindowShell};

const MAX_TOTAL_AUXILIARY_WINDOWS: usize = WORKBENCH_MAX_AUXILIARY_WINDOWS;

pub(super) type AuxWindowKey = (u64, WorkbenchId, String);

/// A reservation is pending until its own builder attaches the live window.
/// Both states count against the auxiliary window limit.
struct WindowSlot<M, H> {
    attempt_id: u64,
    meta: M,
    handle: Option<H>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpenReservation<H> {
    AlreadyOpen(H),
    AlreadyPending,
    /// New attempt and the previous window to close when changing displays.
    Reserved(u64, Option<H>),
}

/// Fences delayed builders and completions against close/reopen of the same key.
pub(super) struct FencedWindowRegistry<K, M, H> {
    next_attempt_id: u64,
    slots: BTreeMap<K, WindowSlot<M, H>>,
}

pub(super) type AuxiliaryWindowRegistry<H = AnyWindowHandle> =
    FencedWindowRegistry<AuxWindowKey, (), H>;
/// One console per parent, reused while the operator display stays the same.
pub(super) type PresenterWindowRegistry<H = AnyWindowHandle> =
    FencedWindowRegistry<u64, DisplayId, H>;

impl<K, M, H> Default for FencedWindowRegistry<K, M, H> {
    fn default() -> Self {
        Self {
            next_attempt_id: 1,
            slots: BTreeMap::new(),
        }
    }
}

impl<K: Ord, M: PartialEq, H: Copy + PartialEq> FencedWindowRegistry<K, M, H> {
    fn begin_open(&mut self, key: K, meta: M) -> OpenReservation<H> {
        if let Some(slot) = self.slots.get(&key)
            && slot.meta == meta
        {
            return slot.handle.map_or(
                OpenReservation::AlreadyPending,
                OpenReservation::AlreadyOpen,
            );
        }
        let attempt_id = self.next_attempt_id;
        self.next_attempt_id = self.next_attempt_id.wrapping_add(1).max(1);
        let slot = WindowSlot {
            attempt_id,
            meta,
            handle: None,
        };
        let replaced = self.slots.insert(key, slot).and_then(|prev| prev.handle);
        OpenReservation::Reserved(attempt_id, replaced)
    }

    fn attach_in_builder(&mut self, key: &K, attempt_id: u64, handle: H) -> bool {
        let Some(slot) = self.slots.get_mut(key) else {
            return false;
        };
        if slot.attempt_id != attempt_id || slot.handle.is_some() {
            return false;
        }
        slot.handle = Some(handle);
        true
    }

    fn finish_open_ok(&mut self, key: &K, attempt_id: u64, handle: H, still_valid: bool) -> bool {
        let registered = self
            .slots
            .get(key)
            .is_some_and(|slot| slot.attempt_id == attempt_id && slot.handle == Some(handle));
        if registered && !still_valid {
            self.slots.remove(key);
        }
        registered && still_valid
    }

    fn finish_open_err(&mut self, key: &K, attempt_id: u64) -> bool {
        if self
            .slots
            .get(key)
            .is_none_or(|slot| slot.attempt_id != attempt_id)
        {
            return false;
        }
        self.slots.remove(key);
        true
    }

    fn remove_key(&mut self, key: &K) -> Option<H> {
        self.slots.remove(key)?.handle
    }

    fn open_handle(&self, key: &K) -> Option<H> {
        self.slots.get(key)?.handle
    }

    fn remove_by_handle(&mut self, mut matches: impl FnMut(&H) -> bool) -> Option<K> {
        self.slots
            .extract_if(.., |_, slot| slot.handle.as_ref().is_some_and(&mut matches))
            .next()
            .map(|(key, _)| key)
    }

    fn contains_key(&self, key: &K) -> bool {
        self.slots.contains_key(key)
    }

    fn take_all(&mut self) -> Vec<H> {
        std::mem::take(&mut self.slots)
            .into_values()
            .filter_map(|slot| slot.handle)
            .collect()
    }
}

impl<H: Copy + PartialEq> AuxiliaryWindowRegistry<H> {
    /// At capacity an existing reservation can still be focused or awaited.
    fn reserve_auxiliary(
        &mut self,
        key: AuxWindowKey,
        max_total: usize,
    ) -> Option<OpenReservation<H>> {
        (self.slots.len() < max_total || self.contains_key(&key)).then(|| self.begin_open(key, ()))
    }

    fn for_parent(&self, parent_window_id: u64) -> Vec<H> {
        self.slots
            .iter()
            .filter(|(key, _)| key.0 == parent_window_id)
            .filter_map(|(_, slot)| slot.handle)
            .collect()
    }

    fn take_for_parent(&mut self, parent_window_id: u64) -> Vec<H> {
        self.slots
            .extract_if(.., |key, _| key.0 == parent_window_id)
            .filter_map(|(_, slot)| slot.handle)
            .collect()
    }
}

pub(in crate::ui) struct LocalOpen {
    prepared: anyhow::Result<player::Prepared>,
    decoded: Option<(DecodeScope, Decoded)>,
    audio_cover: Option<platform::DecodedAudioCover>,
}

impl LocalOpen {
    pub(in crate::ui) fn spawn(
        path: PathBuf,
        cached: Option<Arc<LocalDirectory>>,
        request: Option<PhotoRequest>,
        executor: &BackgroundExecutor,
    ) -> Task<Self> {
        executor.spawn(async move {
            let prepared = player::prepare(&path, cached);
            Self::decode(prepared, request).await
        })
    }

    pub(in crate::ui) fn spawn_archive(
        archive: PathBuf,
        entry: String,
        cached: Option<Arc<ArchiveDirectory>>,
        request: Option<PhotoRequest>,
        executor: &BackgroundExecutor,
    ) -> Task<Self> {
        executor.spawn(async move {
            let prepared = player::prepare_archive(&archive, Some(&entry), cached);
            Self::decode(prepared, request).await
        })
    }

    pub(in crate::ui) async fn decode(
        prepared: anyhow::Result<player::Prepared>,
        request: Option<PhotoRequest>,
    ) -> Self {
        let decoded = match (request, &prepared) {
            (Some(req), Ok(item)) => {
                let scope = req.scope.clone();
                req.decode_open(item).await.map(|frame| (scope, frame))
            }
            _ => None,
        };
        let audio_cover = match &prepared {
            Ok(item) if item.kind() == Some(iris_core::library::Kind::Audio) => {
                item.target().and_then(platform::decode_audio_cover)
            }
            _ => None,
        };
        Self {
            prepared,
            decoded,
            audio_cover,
        }
    }

    // Clearing history can revoke an already completed decode before UI commit.
    pub(in crate::ui) fn select(
        mut self,
    ) -> (
        anyhow::Result<player::Prepared>,
        Option<Decoded>,
        Option<platform::DecodedAudioCover>,
    ) {
        let frame = self.decoded.and_then(|(scope, result)| {
            (scope.live()
                && self
                    .prepared
                    .as_mut()
                    .is_ok_and(|item| result.frame.select(item)))
            .then_some(result)
        });
        (self.prepared, frame, self.audio_cover)
    }
}

/// A new window has no directory or photo cache yet. Its first decode can
/// run alongside session and window creation, before the shell exists.
pub(crate) struct LaunchPaths {
    pub(in crate::ui) plan: OpenBatchPlan,
    pub(in crate::ui) opening: Option<(LaunchDecode, Task<LocalOpen>)>,
}

impl LaunchPaths {
    pub(in crate::ui) fn new(paths: Vec<PathBuf>) -> Self {
        Self {
            plan: plan_open_paths(paths),
            opening: None,
        }
    }

    pub(in crate::ui) fn start(&mut self, executor: &BackgroundExecutor) {
        if let OpenMediaBatchAction::SinglePath(path) = &self.plan.media_action {
            let (scope, request) = LaunchDecode::begin();
            let task = LocalOpen::spawn(path.clone(), None, Some(request), executor);
            self.opening = Some((scope, task));
        }
    }
}

/// Open intent for an existing shell or a new window once its session is ready.
pub(crate) enum WindowLaunchAction {
    /// Local files/folders/subtitles/packages (or empty for `Cmd/Ctrl+N`).
    Paths(Box<LaunchPaths>),
    /// Open a local, HTTP, or plugin media URI with optional display title.
    MediaUri {
        uri: MediaUri,
        title: Option<String>,
    },
    /// Open a local or plugin folder (e.g. right-click folder -> "Open in New Window").
    Folder {
        uri: MediaUri,
        folder_id: Option<String>,
    },
    /// Open a user-submitted stream/plugin URL from the Open URL dialog.
    UserUrl { url: String, resolver: String },
}

impl WindowLaunchAction {
    pub(crate) fn paths(paths: Vec<PathBuf>) -> Self {
        Self::Paths(Box::new(LaunchPaths::new(paths)))
    }

    fn dispatch_existing(
        self,
        shell: &mut WindowShell,
        window: Option<&mut Window>,
        cx: &mut gpui::Context<WindowShell>,
    ) {
        let notify = matches!(self, Self::MediaUri { .. });
        shell.dispatch_launch_action_now(self, window, cx);
        if notify {
            shell.notify_ui(cx);
        }
    }

    /// Only start a window's work after its profile has been restored.
    pub(crate) fn start(
        mut self,
        executor: &BackgroundExecutor,
    ) -> (Task<anyhow::Result<Session>>, Self) {
        let session = executor.spawn(async { Session::new() });
        if let Self::Paths(paths) = &mut self {
            paths.start(executor);
        }
        (session, self)
    }
}

impl WindowManager {
    /// Records normal-mode startup completion in `startup-health.json` exactly once after
    /// the first window settles (never writes success in Safe Mode).
    pub(in crate::ui) fn notify_first_window_settled(cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let mgr = cx.global_mut::<Self>();
        if mgr.launch_mode.is_safe_mode() || mgr.startup_settled_recorded {
            return;
        }
        mgr.startup_settled_recorded = true;
        if let Some(health) = mgr.startup_health.as_mut() {
            health.mark_startup_succeeded(current_unix_ms());
        }
    }

    /// Cleanly relaunches Iris in normal mode from Safe Mode: flushes all stores/settings
    /// via `shutdown_all_for_quit` BEFORE releasing the primary single-instance lock, then
    /// spawns a detached normal process (with `--safe-mode` stripped) and exits cleanly so
    /// the spawned normal process can never race profile reads against exiting Safe Mode writes.
    pub(in crate::ui) fn relaunch_normal_from_safe_mode(cx: &mut App) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let loc = Self::live_windows(cx)
            .first()
            .and_then(|w| w.shell.upgrade())
            .map(|s| s.read(cx).ui_locale())
            .unwrap_or(UiLocale::En);
        Self::shutdown_all_for_quit(cx);
        crate::instance::release_primary_instance_lock();
        if let Err(err) = platform::relaunch_normal() {
            log::error!("failed to relaunch Iris in normal mode: {err:#}");
            platform::show_profile_error(loc.pick(
                "无法以正常模式重新启动 Iris，请手动重新打开应用。",
                "Failed to relaunch Iris normally. Please reopen Iris manually.",
            ));
        }
        cx.quit();
    }

    /// Collect fresh per-window stream identities at both preview and commit.
    /// Two windows served by the same plugin are separate playback sessions.
    pub(in crate::ui) fn peer_preset_streams(
        exclude_window_id: u64,
        cx: &App,
    ) -> BTreeSet<iris_app::PresetStream> {
        let mut active = BTreeSet::new();
        let Some(mgr) = cx.try_global::<Self>() else {
            return active;
        };
        for win in &mgr.windows {
            if win.id != exclude_window_id
                && win.is_live()
                && let Some(shell) = win.shell.upgrade()
            {
                active.extend(shell.read(cx).app.active_preset_streams());
            }
        }
        active
    }

    /// Open or focus one auxiliary view of this exact parent workbench.
    pub(in crate::ui) fn open_or_focus_auxiliary_window(
        parent_window_id: u64,
        workbench_id: WorkbenchId,
        target_id: String,
        cx: &mut App,
    ) {
        cx.defer(move |cx| {
            Self::open_or_focus_auxiliary_window_now(parent_window_id, workbench_id, target_id, cx);
        });
    }

    fn child_window_parent(id: u64, cx: &App) -> Option<ManagedWindow> {
        let mgr = cx.try_global::<Self>()?;
        if mgr.shutting_down_app {
            return None;
        }
        mgr.windows
            .iter()
            .find(|w| w.id == id && w.is_live())
            .cloned()
    }

    fn open_or_focus_auxiliary_window_now(
        parent_window_id: u64,
        workbench_id: WorkbenchId,
        target_id: String,
        cx: &mut App,
    ) {
        let Some(parent) = Self::child_window_parent(parent_window_id, cx) else {
            return;
        };
        if cx.global::<Self>().launch_mode.is_safe_mode() {
            return;
        }
        let key = (parent_window_id, workbench_id, target_id.clone());
        let Some(parent_shell) = parent.shell.upgrade() else {
            return;
        };
        let (initial_size, aux_title, owner_pinned) = {
            let shell = parent_shell.read(cx);
            let owner_pinned = shell.is_native_always_on_top();
            let Some(wb) = shell.app.active_custom_workbench().filter(|wb| {
                wb.workbench_instance_id == workbench_id && wb.auxiliary_open.contains(&target_id)
            }) else {
                return;
            };
            let initial_size = wb
                .spec
                .auxiliary
                .iter()
                .find(|a| a.id == target_id)
                .and_then(|a| a.initial_size)
                .map(|[w, h]| size(px(w as f32), px(h as f32)))
                .unwrap_or_else(|| size(px(420.), px(320.)));
            let plugin_name = shell.plugins().display_name(&wb.plugin_id);
            (
                initial_size,
                format!("{plugin_name} · {target_id} — Iris"),
                owner_pinned,
            )
        };

        let attempt_id = match cx
            .global_mut::<Self>()
            .auxiliary_windows
            .reserve_auxiliary(key.clone(), MAX_TOTAL_AUXILIARY_WINDOWS)
        {
            Some(OpenReservation::AlreadyOpen(handle)) => {
                if let Some(typed) =
                    handle.downcast::<crate::ui::workbench_view::AuxiliaryWorkbenchWindow>()
                {
                    let _ = typed.update(cx, |view, window, cx| {
                        view.apply_always_on_top(window, owner_pinned, owner_pinned);
                        window.activate_window();
                        cx.activate(true);
                    });
                } else {
                    let _ = handle.update(cx, |_, window, cx| {
                        if owner_pinned {
                            platform::set_always_on_top(window, true);
                        }
                        window.activate_window();
                        cx.activate(true);
                    });
                }
                return;
            }
            Some(OpenReservation::AlreadyPending) => return,
            None => {
                parent_shell.update(cx, |shell, cx| {
                    shell.app.close_auxiliary_window(&target_id);
                    let msg = match shell.ui_locale() {
                        UiLocale::ZhHans => {
                            format!("辅助窗口数量已达上限（最多 {MAX_TOTAL_AUXILIARY_WINDOWS} 个）")
                        }
                        UiLocale::En => {
                            format!(
                                "Maximum auxiliary windows reached ({MAX_TOTAL_AUXILIARY_WINDOWS})"
                            )
                        }
                    };
                    shell.show_toast(msg, cx);
                });
                return;
            }
            Some(OpenReservation::Reserved(attempt_id, _)) => attempt_id,
        };

        let options = Self::build_auxiliary_window_options(&parent, initial_size, aux_title, cx);
        let parent_root = parent.root.clone();
        let key_in_builder = key.clone();
        let open_task = cx.open_window(options, move |window, cx| {
            platform::sync_window_icon(window);
            let initial_pinned = parent_root.upgrade().map_or(owner_pinned, |root| {
                root.read(cx)
                    .shell_entity()
                    .read(cx)
                    .is_native_always_on_top()
            });
            if initial_pinned {
                platform::set_always_on_top(window, true);
            }
            let view = cx.new(|cx| {
                crate::ui::workbench_view::AuxiliaryWorkbenchWindow::new(
                    parent_root,
                    target_id,
                    workbench_id,
                    initial_pinned,
                    cx,
                )
            });
            // The parent may have switched workbenches or closed+reopened this target while GPUI
            // opened the window. Only the matching attempt generation may claim the slot.
            let attached = cx.has_global::<Self>()
                && cx.global_mut::<Self>().auxiliary_windows.attach_in_builder(
                    &key_in_builder,
                    attempt_id,
                    window.window_handle(),
                );
            if !attached {
                window.remove_window();
            }
            view
        });

        cx.spawn(async move |cx| {
            let opened = open_task.await;
            cx.update(|cx| {
                Self::finish_open_auxiliary_window(
                    parent,
                    workbench_id,
                    key,
                    attempt_id,
                    opened,
                    cx,
                )
            });
        })
        .detach();
    }

    fn child_window_options(
        bounds: Bounds<Pixels>,
        display_id: Option<DisplayId>,
        title: String,
        minimum: gpui::Size<Pixels>,
    ) -> WindowOptions {
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            display_id,
            titlebar: Some(TitlebarOptions {
                title: Some(title.into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            window_min_size: Some(minimum),
            app_id: Some("app.iris.player".into()),
            ..Default::default()
        }
    }

    fn build_auxiliary_window_options(
        parent: &ManagedWindow,
        initial_size: gpui::Size<Pixels>,
        aux_title: String,
        cx: &mut App,
    ) -> WindowOptions {
        let parent_geom = parent
            .handle
            .update(cx, |_, window, cx| {
                let b = window.bounds();
                let disp = window.display(cx).map(|d| (d.id(), d.visible_bounds()));
                (b, disp)
            })
            .ok();
        let target_display = parent_geom
            .and_then(|(_, display)| display)
            .filter(usable_display)
            .or_else(|| {
                cx.primary_display()
                    .into_iter()
                    .chain(cx.displays())
                    .map(|d| (d.id(), d.visible_bounds()))
                    .find(usable_display)
            });
        let bounds = clamp_auxiliary_window_bounds(
            initial_size,
            parent_geom.map(|(b, _)| b),
            target_display.map(|(_, b)| b),
        );
        Self::child_window_options(
            bounds,
            target_display.map(|(id, _)| id),
            aux_title,
            WORKBENCH_MIN_SIZE,
        )
    }

    fn finish_fenced_window_open<V: 'static>(
        label: &'static str,
        opened: anyhow::Result<WindowHandle<V>>,
        activate: impl FnOnce(&mut Window, &mut App),
        finish_ok: impl FnOnce(&mut Self, AnyWindowHandle) -> bool,
        finish_err: impl FnOnce(&mut App),
        cx: &mut App,
    ) {
        if !cx.has_global::<Self>() {
            if let Ok(handle) = opened {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
            return;
        }
        match opened {
            Ok(handle) => {
                let keep_open = finish_ok(cx.global_mut::<Self>(), handle.into());
                let _ = handle.update(cx, |_, window, cx| {
                    if keep_open {
                        activate(window, cx);
                    } else {
                        window.remove_window();
                    }
                });
            }
            Err(err) => {
                log::warn!("opening {label} window failed: {err:#}");
                finish_err(cx);
            }
        }
    }

    fn finish_open_auxiliary_window(
        parent: ManagedWindow,
        workbench_id: WorkbenchId,
        key: AuxWindowKey,
        attempt_id: u64,
        opened: anyhow::Result<WindowHandle<crate::ui::workbench_view::AuxiliaryWorkbenchWindow>>,
        cx: &mut App,
    ) {
        let still_matching = parent.shell.upgrade().is_some_and(|shell| {
            shell
                .read(cx)
                .app
                .active_custom_workbench()
                .is_some_and(|wb| {
                    wb.workbench_instance_id == workbench_id && wb.auxiliary_open.contains(&key.2)
                })
        });
        Self::finish_fenced_window_open(
            "auxiliary workbench",
            opened,
            |window, _| window.activate_window(),
            |mgr, raw| {
                mgr.auxiliary_windows
                    .finish_open_ok(&key, attempt_id, raw, still_matching)
            },
            |cx| {
                let owned_slot = cx
                    .global_mut::<Self>()
                    .auxiliary_windows
                    .finish_open_err(&key, attempt_id);
                if owned_slot
                    && still_matching
                    && let Some(shell) = parent.shell.upgrade()
                {
                    shell.update(cx, |shell, cx| {
                        shell.app.close_auxiliary_window(&key.2);
                        shell.notify_ui(cx);
                    });
                }
            },
            cx,
        );
    }

    /// Closes a single auxiliary workbench window belonging to `parent_window_id`.
    pub(in crate::ui) fn close_auxiliary_window(
        parent_window_id: u64,
        workbench_id: WorkbenchId,
        target_id: &str,
        cx: &mut App,
    ) {
        if !cx.has_global::<Self>() {
            return;
        }
        let key = (parent_window_id, workbench_id, target_id.to_owned());
        if let Some(handle) = cx.global_mut::<Self>().auxiliary_windows.remove_key(&key) {
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            });
        }
    }

    /// Closes every open auxiliary workbench window belonging to `parent_window_id`.
    pub(in crate::ui) fn close_auxiliary_windows_for_parent(parent_window_id: u64, cx: &mut App) {
        let handles = Self::take_auxiliary_windows_for_parent(parent_window_id, cx);
        if !handles.is_empty() {
            cx.defer(move |cx| {
                for handle in handles {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
            });
        }
    }

    fn take_auxiliary_windows_for_parent(
        parent_window_id: u64,
        cx: &mut App,
    ) -> Vec<AnyWindowHandle> {
        if !cx.has_global::<Self>() {
            return Vec::new();
        }
        cx.global_mut::<Self>()
            .auxiliary_windows
            .take_for_parent(parent_window_id)
    }

    // The operator can switch audience displays while the window is still
    // opening. Read the same target as the in-window badge at activation time.
    fn presenter_title(
        parent: &ManagedWindow,
        control_display: DisplayId,
        initial_target: usize,
        cx: &App,
    ) -> Option<String> {
        let shell = parent.shell.upgrade()?;
        let shell = shell.read(cx);
        if shell.chrome.presenter_origin_display != Some(control_display) {
            return None;
        }
        let target = shell
            .chrome
            .presenter_target_display_num
            .unwrap_or(initial_target);
        Some(match shell.ui_locale() {
            UiLocale::ZhHans => format!("投屏控制台 · 显示器 {target} — Iris"),
            UiLocale::En => format!("Presenter Control · Display {target} — Iris"),
        })
    }

    fn activate_presenter(window: &mut Window, title: &str, cx: &mut App) {
        window.set_window_title(title);
        window.activate_window();
        cx.activate(true);
    }

    /// Opens or focuses the companion Presenter Control Window on `control_display` for a parent
    /// player window presenting fullscreen on another display (#324).
    pub(in crate::ui) fn open_presenter_control(
        parent_window_id: u64,
        control_display: DisplayId,
        target_display_num: usize,
        cx: &mut App,
    ) {
        let Some(parent) = Self::child_window_parent(parent_window_id, cx) else {
            return;
        };
        let Some(title) = Self::presenter_title(&parent, control_display, target_display_num, cx)
        else {
            return;
        };

        let (attempt_id, replaced_handle) = match cx
            .global_mut::<Self>()
            .presenter_windows
            .begin_open(parent_window_id, control_display)
        {
            OpenReservation::AlreadyOpen(handle) => {
                let _ = handle.update(cx, |_, window, cx| {
                    Self::activate_presenter(window, &title, cx);
                });
                return;
            }
            OpenReservation::AlreadyPending => return,
            OpenReservation::Reserved(attempt_id, replaced_handle) => (attempt_id, replaced_handle),
        };
        if let Some(old_handle) = replaced_handle {
            let _ = old_handle.update(cx, |_, window, _| window.remove_window());
        }

        let work_area = cx
            .displays()
            .into_iter()
            .find(|d| d.id() == control_display)
            .map(|d| (d.id(), d.visible_bounds()))
            .filter(usable_display)
            .map(|(_, area)| area);
        let bounds = clamp_presenter_window_bounds(
            size(px(PRESENTER_DEFAULT_W), px(PRESENTER_DEFAULT_H)),
            work_area,
        );
        let options = Self::child_window_options(
            bounds,
            Some(control_display),
            title,
            size(px(PRESENTER_MIN_W), px(PRESENTER_MIN_H)),
        );

        let parent_root = parent.root.clone();
        let parent_handle = parent.handle;
        let open_task = cx.open_window(options, move |window, cx| {
            platform::sync_window_icon(window);
            platform::sync_window_appearance(window, ThemeTokens::of(cx).is_dark(), cx);
            let view = cx.new(|cx| {
                PresenterControlWindow::new(parent_root, parent_handle, target_display_num, cx)
            });
            let attached = cx.has_global::<Self>()
                && cx.global_mut::<Self>().presenter_windows.attach_in_builder(
                    &parent_window_id,
                    attempt_id,
                    window.window_handle(),
                );
            if !attached {
                window.remove_window();
            }
            view
        });

        cx.spawn(async move |cx| {
            let opened = open_task.await;
            cx.update(|cx| {
                Self::finish_open_presenter_control(
                    parent,
                    control_display,
                    target_display_num,
                    attempt_id,
                    opened,
                    cx,
                );
            });
        })
        .detach();
    }

    fn finish_open_presenter_control(
        parent: ManagedWindow,
        control_display: DisplayId,
        target_display_num: usize,
        attempt_id: u64,
        opened: anyhow::Result<WindowHandle<PresenterControlWindow>>,
        cx: &mut App,
    ) {
        let title = Self::presenter_title(&parent, control_display, target_display_num, cx);
        let still_presenting = title.is_some();
        let pid = parent.id;
        Self::finish_fenced_window_open(
            "presenter control",
            opened,
            |window, cx| {
                if let Some(title) = title {
                    Self::activate_presenter(window, &title, cx);
                }
            },
            move |mgr, raw| {
                mgr.presenter_windows
                    .finish_open_ok(&pid, attempt_id, raw, still_presenting)
            },
            move |cx| {
                let _ = cx
                    .global_mut::<Self>()
                    .presenter_windows
                    .finish_open_err(&pid, attempt_id);
            },
            cx,
        );
    }

    /// Returns all currently open auxiliary workbench window handles belonging to `parent_window_id`.
    pub(in crate::ui) fn auxiliary_windows_for_parent(
        parent_window_id: u64,
        cx: &App,
    ) -> Vec<AnyWindowHandle> {
        cx.try_global::<Self>()
            .map(|mgr| mgr.auxiliary_windows.for_parent(parent_window_id))
            .unwrap_or_default()
    }

    pub(in crate::ui) fn presenter_control(
        parent_window_id: u64,
        cx: &App,
    ) -> Option<WindowHandle<PresenterControlWindow>> {
        cx.try_global::<Self>()?
            .presenter_windows
            .open_handle(&parent_window_id)?
            .downcast::<PresenterControlWindow>()
    }

    /// Closes the Presenter Control Window belonging to `parent_window_id`, if any.
    pub(in crate::ui) fn close_presenter_control(parent_window_id: u64, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        if let Some(handle) = cx
            .global_mut::<Self>()
            .presenter_windows
            .remove_key(&parent_window_id)
        {
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            });
        }
    }

    /// Returns whether any window other than `window_id` is currently registered and alive.
    pub(in crate::ui) fn has_other_windows(window_id: u64, cx: &App) -> bool {
        cx.try_global::<Self>()
            .is_some_and(|mgr| mgr.windows.iter().any(|w| w.id != window_id && w.is_live()))
    }

    // GPUI has one process keymap. Only the foreground player's catalog may
    // claim keys, including when an inactive sibling gets a plugin notification.
    pub(in crate::ui) fn is_keymap_owner(window_id: u64, cx: &App) -> bool {
        cx.try_global::<Self>()
            .and_then(|mgr| mgr.windows.iter().find(|window| window.is_live()))
            .is_none_or(|window| window.id == window_id)
    }

    pub(super) fn live_windows(cx: &App) -> Vec<ManagedWindow> {
        // on_window_closed owns removal and the associated child and claim cleanup.
        cx.try_global::<Self>()
            .into_iter()
            .flat_map(|mgr| &mgr.windows)
            .filter(|w| w.is_live())
            .cloned()
            .collect()
    }

    fn build_window_options(
        window_bounds: WindowBounds,
        display_id: Option<DisplayId>,
        cx: &App,
    ) -> WindowOptions {
        let tokens = ThemeTokens::of(cx);
        let traffic_light_position = platform::IS_MACOS.then(|| {
            let tb_h = f32::from(tokens.titlebar_h);
            let top_inset = ((tb_h - 16.) * 0.5).clamp(4., 12.);
            point(px(12.), px(top_inset))
        });
        WindowOptions {
            window_bounds: Some(window_bounds),
            display_id,
            titlebar: Some(TitlebarOptions {
                title: Some("Iris".into()),
                appears_transparent: true,
                traffic_light_position,
            }),
            window_min_size: Some(WORKBENCH_MIN_SIZE),
            // GPUI 0.3.0 clears `Opaque` windows to solid white (D3D11) / alpha=1.0 black (Metal),
            // hiding Iris's native video underlay. `Transparent` clears to alpha=0.0; on Windows,
            // the video surface resets Win11's accent tint during attachment.
            window_background: WindowBackgroundAppearance::Transparent,
            app_owns_titlebar_drag: true,
            // GPUI defaults to 30 Hz when unfocused or in low power mode.
            // A visible player can be on another display. Let its scrolling
            // overlays follow native frame callbacks even without input.
            inactive_frame_interval: None,
            low_power_frame_interval: None,
            app_id: Some("app.iris.player".into()),
            ..Default::default()
        }
    }

    pub(super) fn open_window_inner(
        session: Task<anyhow::Result<Session>>,
        first_startup: Option<StartupWorkbench>,
        launch_action: WindowLaunchAction,
        anchor_id: Option<u64>,
        cx: &mut App,
    ) -> Task<anyhow::Result<u64>> {
        // Reserve the id and keep the app alive across *both* async operations.
        // A failed session must release this reservation just like a failed window.
        let mgr = cx.global_mut::<Self>();
        mgr.pending_opens += 1;
        let window_id = mgr.next_id;
        mgr.next_id = mgr.next_id.wrapping_add(1).max(1);
        let is_secondary = first_startup.is_none();
        cx.spawn(async move |cx| {
            let opened = match session.await {
                Ok(session) => {
                    cx.update(|cx| {
                        Self::create_window(
                            window_id,
                            session,
                            first_startup,
                            launch_action,
                            anchor_id,
                            cx,
                        )
                    })
                    .await
                }
                Err(err) => Err(err),
            };
            cx.update(|cx| {
                let mgr = cx.global_mut::<Self>();
                mgr.pending_opens -= 1;
                anyhow::ensure!(!mgr.shutting_down_app, "application is shutting down");
                let result = opened.and_then(|handle| {
                    anyhow::ensure!(
                        cx.global::<Self>()
                            .windows
                            .iter()
                            .any(|w| w.handle == handle && w.is_live()),
                        "window was closed or failed to initialize before activation"
                    );
                    handle.update(cx, |_, window, _| window.activate_window())?;
                    cx.activate(true);
                    Self::refresh_macos_now_playing(cx);
                    Ok(window_id)
                });
                if is_secondary && result.is_err() {
                    Self::quit_if_idle(cx);
                }
                result
            })
        })
    }

    fn resolve_new_window_placement(
        initial: iris_app::InitialWindowState,
        anchor_id: Option<u64>,
        is_secondary: bool,
        cx: &mut App,
    ) -> (WindowBounds, Option<DisplayId>) {
        let displays: Vec<(DisplayId, Bounds<Pixels>)> = cx
            .displays()
            .into_iter()
            .map(|d| (d.id(), d.visible_bounds()))
            .collect();
        let primary = cx.primary_display().map(|d| (d.id(), d.visible_bounds()));
        if !is_secondary {
            return resolve_window_placement(initial, &displays, primary);
        }
        let anchor_info = Self::resolve_anchor_geometry(anchor_id, cx);
        let mut screens = primary
            .into_iter()
            .chain(displays.iter().copied())
            .filter(usable_display);
        let target_display = anchor_info
            .and_then(|(_, _, display)| display)
            .and_then(|id| screens.clone().find(|(candidate, _)| *candidate == id))
            .or_else(|| screens.next());
        let sz = initial.size;
        let default_sz = size(px(sz.0), px(sz.1));
        let bounds = match target_display {
            Some((_, d_bounds)) => cascade_window_bounds(
                anchor_info.map(|(b, _, _)| b),
                anchor_info.is_some_and(|(_, normal, _)| normal),
                default_sz,
                d_bounds,
            ),
            None => Bounds::new(point(px(40.), px(40.)), default_sz),
        };
        (
            WindowBounds::Windowed(bounds),
            target_display.map(|(id, _)| id),
        )
    }

    fn create_window(
        window_id: u64,
        session: Session,
        first_startup: Option<StartupWorkbench>,
        launch_action: WindowLaunchAction,
        anchor_id: Option<u64>,
        cx: &mut App,
    ) -> Task<anyhow::Result<WindowHandle<IrisWindow>>> {
        let mgr = cx.global::<Self>();
        if mgr.shutting_down_app {
            return Task::ready(Err(anyhow::anyhow!("application is shutting down")));
        }
        let launch_mode = mgr.launch_mode;
        let plugin_host = Arc::clone(&mgr.plugin_host);
        let plugin_updater = mgr.plugin_updater.as_ref().map(Arc::clone);
        let initial_gh_mirror = (!launch_mode.is_safe_mode())
            .then(|| {
                mgr.windows
                    .iter()
                    .find(|w| w.is_live())
                    .and_then(|w| w.shell.upgrade())
            })
            .flatten();
        let gh_mirror = initial_gh_mirror.map(|e| e.read(cx).plugins().export_github_mirror());

        // Session creation and GPUI's window creation both yield. Snapshot
        // geometry here, but inherit preferences only when registering the
        // shell, so a concurrent privacy edit cannot be lost.
        enum Startup {
            Loaded(Box<StartupWorkbench>),
            Inherit(gpui::Entity<WindowShell>),
        }
        let is_secondary = first_startup.is_none();
        let startup = if let Some(first) = first_startup {
            Startup::Loaded(Box::new(first))
        } else if let Some(source) = Self::secondary_source(anchor_id, cx) {
            Startup::Inherit(source)
        } else {
            match StartupWorkbench::load() {
                Ok(startup) => Startup::Loaded(Box::new(startup)),
                Err(err) => return Task::ready(Err(err.into())),
            }
        };
        let initial = match &startup {
            Startup::Loaded(s) => s.initial_window_state(),
            Startup::Inherit(source) => iris_app::initial_window_state(source.read(cx).settings()),
        };
        let (window_bounds, display_id) =
            Self::resolve_new_window_placement(initial, anchor_id, is_secondary, cx);
        let options = Self::build_window_options(window_bounds, display_id, cx);
        cx.open_window(options, move |window, cx| {
            let startup = match startup {
                Startup::Loaded(s) => *s,
                Startup::Inherit(source) => Self::secondary_source(anchor_id, cx)
                    .unwrap_or(source)
                    .read(cx)
                    .app
                    .clone_workbench_for_secondary_window(),
            };
            let init = WindowInitSpec {
                window_id,
                session,
                plugin_host,
                plugin_updater,
                startup,
                launch_mode,
            };
            let view = cx.new(|cx| IrisWindow::new_with_mode(init, window, cx));
            let shell = view.read(cx).shell_entity();
            if cx.global::<Self>().shutting_down_app
                || shell.read(cx).viewport.video.borrow().is_none()
            {
                window.remove_window();
                return view;
            }
            shell.update(cx, |m, cx| {
                m.finish_startup(launch_action, window, cx);
                if !is_secondary {
                    m.maybe_prompt_portable_import(window, cx);
                }
                m.app
                    .mirror_updater_state(cx.global::<Self>().updater.state().clone());
                if let Some(mirror) = gh_mirror {
                    let _ = m.app.plugins_mut().apply_github_mirror(&mirror);
                }
                m.notify_ui(cx);
            });
            // GPUI paints and runs deferred callbacks before the task resolves. Register the
            // root now so a peer close, settings broadcast or app quit sees the new shell.
            let handle = window
                .window_handle()
                .downcast::<IrisWindow>()
                .expect("GPUI created this window with an IrisWindow root");
            let shutdown = shell.read(cx).shutdown.clone();
            cx.global_mut::<Self>().windows.insert(
                0,
                ManagedWindow {
                    id: window_id,
                    handle,
                    root: view.downgrade(),
                    shell: shell.downgrade(),
                    shutdown,
                },
            );
            shell.update(cx, |m, cx| m.refresh_dynamic_bindings(cx));
            view
        })
    }

    fn resolve_anchor_geometry(
        anchor_id: Option<u64>,
        cx: &mut App,
    ) -> Option<(Bounds<Pixels>, bool, Option<DisplayId>)> {
        let windows = Self::live_windows(cx);
        let target = anchor_id
            .and_then(|id| windows.iter().find(|w| w.id == id))
            .or_else(|| windows.first())
            .cloned()?;
        target
            .handle
            .update(cx, |iris, window, cx| {
                let mut bounds = window.bounds();
                let mut normal = is_normal_window(window);
                // Cascade from the same normal size that exiting the workbench
                // restores. Its temporary frame belongs only to the source window.
                if normal
                    && let Some(wb) = iris.shell_entity().read(cx).app.active_custom_workbench()
                {
                    if let Some((width, height)) = wb.pre_enter_normal_size {
                        bounds.size = size(px(width as f32), px(height as f32));
                    } else {
                        normal = false;
                    }
                }
                let display_id = window.display(cx).map(|d| d.id());
                (bounds, normal, display_id)
            })
            .ok()
    }

    fn secondary_source(anchor_id: Option<u64>, cx: &App) -> Option<gpui::Entity<WindowShell>> {
        let windows = Self::live_windows(cx);
        anchor_id
            .and_then(|id| windows.iter().find(|w| w.id == id))
            .or_else(|| windows.first())
            .and_then(|w| w.shell.upgrade())
    }

    /// Spawns an empty cascaded window (`Cmd/Ctrl+N`, File → New Window, App Menu, Palette).
    pub(crate) fn spawn_new_empty_window(anchor_id: Option<u64>, cx: &mut App) {
        Self::spawn_window_with_action(anchor_id, WindowLaunchAction::paths(Vec::new()), cx);
    }

    fn report_spawn_window_failure(err: &anyhow::Error, cx: &mut App) {
        log::error!("spawning new window failed: {err:#}");
        if let Some(mru) = Self::live_windows(cx)
            .first()
            .and_then(|w| w.shell.upgrade())
        {
            mru.update(cx, |shell, cx| {
                let loc = shell.ui_locale();
                shell.show_error_toast(feedback::window_open_failed(loc), cx);
            });
        }
    }

    pub(super) fn spawn_window_with_action_task(
        anchor_id: Option<u64>,
        action: WindowLaunchAction,
        cx: &mut App,
    ) -> Task<bool> {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return Task::ready(false);
        }
        let (session, action) = action.start(cx.background_executor());
        let open_task = Self::open_window_inner(session, None, action, anchor_id, cx);
        cx.spawn(async move |cx| {
            if let Err(err) = open_task.await {
                cx.update(|cx| Self::report_spawn_window_failure(&err, cx));
                return false;
            }
            true
        })
    }

    /// Spawns a new cascaded window executing `action`.
    pub(crate) fn spawn_window_with_action(
        anchor_id: Option<u64>,
        action: WindowLaunchAction,
        cx: &mut App,
    ) {
        Self::spawn_window_with_action_task(anchor_id, action, cx).detach();
    }

    /// Handles macOS Dock reopen (`on_reopen`): activates the MRU window if one exists.
    pub(crate) fn activate_or_reopen(cx: &mut App) {
        let windows = Self::live_windows(cx);
        if let Some(mru) = windows.first() {
            let _ = mru.handle.update(cx, |_, window, cx| {
                window.activate_window();
                cx.activate(true);
            });
        } else {
            cx.activate(true);
        }
    }

    /// Routes an external OS open request (macOS Finder/Dock or Windows single-instance IPC).
    /// Acknowledge newly opened windows only after registration.
    pub(crate) fn route_external_open(paths: Vec<PathBuf>, cx: &mut App) -> Task<bool> {
        Self::route_paths(None, OpenOrigin::ExternalOs, paths, cx)
    }

    pub(in crate::ui) fn route_open_paths_from_window(
        source_id: u64,
        origin: OpenOrigin,
        paths: Vec<PathBuf>,
        cx: &mut App,
    ) {
        Self::route_paths(Some(source_id), origin, paths, cx).detach();
    }

    fn route_paths(
        source_id: Option<u64>,
        origin: OpenOrigin,
        paths: Vec<PathBuf>,
        cx: &mut App,
    ) -> Task<bool> {
        Self::route_open(
            source_id,
            origin,
            classify_open_paths(&paths),
            WindowLaunchAction::paths(paths),
            cx,
        )
    }

    pub(in crate::ui) fn route_open_media_uri_from_window(
        source_id: u64,
        origin: OpenOrigin,
        uri: MediaUri,
        title: Option<String>,
        cx: &mut App,
    ) {
        Self::route_open(
            Some(source_id),
            origin,
            OpenBatchTarget::Media,
            WindowLaunchAction::MediaUri { uri, title },
            cx,
        )
        .detach();
    }

    pub(in crate::ui) fn route_open_user_url_from_window(
        source_id: u64,
        origin: OpenOrigin,
        url: String,
        resolver: String,
        cx: &mut App,
    ) {
        Self::route_open(
            Some(source_id),
            origin,
            OpenBatchTarget::Media,
            WindowLaunchAction::UserUrl { url, resolver },
            cx,
        )
        .detach();
    }

    fn route_open(
        source_id: Option<u64>,
        origin: OpenOrigin,
        target: OpenBatchTarget,
        action: WindowLaunchAction,
        cx: &mut App,
    ) -> Task<bool> {
        if cx
            .try_global::<Self>()
            .is_none_or(|mgr| mgr.shutting_down_app)
        {
            return Task::ready(false);
        }
        let windows = Self::live_windows(cx);
        let current = source_id.and_then(|id| windows.iter().position(|w| w.id == id));
        let single_window = windows
            .get(current.unwrap_or(0))
            .and_then(|w| w.shell.upgrade())
            .is_some_and(|e| e.read(cx).settings().single_window);
        let occupancies: Vec<_> = windows
            .iter()
            .map(|w| {
                w.shell
                    .upgrade()
                    .map_or(WindowOccupancy::Idle, |e| e.read(cx).window_occupancy())
            })
            .collect();
        let decision = route_open_request(origin, target, current, &occupancies, single_window);
        let destination = match decision {
            OpenRouteDecision::ActivateOnly => {
                Self::activate_or_reopen(cx);
                return Task::ready(true);
            }
            OpenRouteDecision::OpenNewWindow => None,
            OpenRouteDecision::UseCurrentWindow => current,
            OpenRouteDecision::ReuseWindow(ix)
            | OpenRouteDecision::AttachSubtitles(ix)
            | OpenRouteDecision::ReviewPluginPackage(ix) => Some(ix),
        };
        let Some(win) = destination.and_then(|ix| windows.get(ix)) else {
            return Self::spawn_window_with_action_task(source_id, action, cx);
        };
        // A URL or recent item in the initiating shell does not take focus.
        // Path batches need the actual window for package review and subtitle drops.
        if decision == OpenRouteDecision::UseCurrentWindow
            && !matches!(action, WindowLaunchAction::Paths(_))
        {
            let Some(shell) = win.shell.upgrade() else {
                return Task::ready(false);
            };
            shell.update(cx, |m, cx| action.dispatch_existing(m, None, cx));
            return Task::ready(true);
        }
        let opened = win
            .handle
            .update(cx, |iris, window, cx| {
                window.activate_window();
                if target != OpenBatchTarget::Empty {
                    iris.shell_entity()
                        .update(cx, |m, cx| action.dispatch_existing(m, Some(window), cx));
                }
            })
            .is_ok();
        if opened {
            cx.activate(true);
        }
        Task::ready(opened)
    }

    /// Updates MRU ordering when a window becomes active (and refreshes macOS Now Playing).
    pub(in crate::ui) fn on_window_activated(window_id: u64, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        {
            let mgr = cx.global_mut::<Self>();
            if let Some(pos) = mgr.windows.iter().position(|w| w.id == window_id)
                && pos > 0
            {
                let entry = mgr.windows.remove(pos);
                mgr.windows.insert(0, entry);
            }
        }
        Self::refresh_macos_now_playing(cx);
    }

    /// Called by GPUI after removal, including windows discarded during initialization.
    pub(super) fn on_window_closed(cx: &mut App, closed: gpui::WindowId) {
        if !cx.has_global::<Self>() {
            return;
        }
        let (closed_aux, closed_parent_id) = {
            let mgr = cx.global_mut::<Self>();
            if mgr.shutting_down_app {
                return;
            }
            let aux_key = mgr
                .auxiliary_windows
                .remove_by_handle(|h| h.window_id() == closed);
            if let Some(key) = aux_key {
                let parent_shell = mgr
                    .windows
                    .iter()
                    .find(|w| w.id == key.0)
                    .map(|w| w.shell.clone());
                (Some((key, parent_shell)), None)
            } else if mgr
                .presenter_windows
                .remove_by_handle(|h| h.window_id() == closed)
                .is_some()
            {
                (None, None)
            } else if let Some(index) = mgr
                .windows
                .iter()
                .position(|w| AnyWindowHandle::from(w.handle).window_id() == closed)
            {
                let window_id = mgr.windows.remove(index).id;
                mgr.pending_playback_claims.retain(|&id| id != window_id);
                if mgr.plugin_updater_target == Some(window_id) {
                    mgr.plugin_updater_target = None;
                }
                if mgr.now_playing_owner == Some(window_id) {
                    mgr.now_playing_owner = None;
                }
                (None, Some(window_id))
            } else {
                (None, None)
            }
        };

        if let Some((key, Some(parent_shell))) = closed_aux {
            cx.defer(move |cx| {
                if let Some(shell) = parent_shell.upgrade()
                    && cx
                        .try_global::<Self>()
                        .is_some_and(|mgr| !mgr.auxiliary_windows.contains_key(&key))
                {
                    shell.update(cx, |shell, cx| {
                        if shell
                            .app
                            .active_custom_workbench()
                            .is_some_and(|wb| wb.workbench_instance_id == key.1)
                            && shell.app.close_auxiliary_window(&key.2)
                        {
                            shell.notify_ui(cx);
                        }
                    });
                }
            });
        }
        if let Some(parent_id) = closed_parent_id {
            let child_handles = Self::take_auxiliary_windows_for_parent(parent_id, cx);
            for handle in child_handles {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
            if let Some(presenter_handle) = cx
                .global_mut::<Self>()
                .presenter_windows
                .remove_key(&parent_id)
            {
                let _ = presenter_handle.update(cx, |_, window, _| window.remove_window());
            }
            // Closing a player bypasses PlaybackStopped. Recheck the surviving
            // windows after removal, just as we do after an explicit stop.
            cx.defer(Self::maybe_flush_deferred_github_updates);
        }
        Self::quit_if_idle(cx);
        Self::refresh_macos_now_playing(cx);
    }

    fn quit_if_idle(cx: &App) {
        let mgr = cx.global::<Self>();
        if mgr.pending_opens == 0 && (cx.windows().is_empty() || mgr.windows.is_empty()) {
            // Only on_app_quit may tear down the shared host after normal window closure.
            cx.quit();
        }
    }

    /// Idempotent multi-window application quit sequence:
    /// 1. Closes any open auxiliary workbench windows.
    /// 2. Shuts down background windows first (`persist_settings = false`) so each flushes
    ///    its own `Store` progress and drops `InlineSvgCache` + `VideoSurface` before `Session`,
    ///    without overwriting `settings.conf`.
    /// 3. Shuts down the focused/MRU window (`windows[0]`) with `persist_settings = true`
    ///    so its geometry and the latest shared preferences are written once.
    /// 4. Tears down app-level singletons (`UpdaterController`, `PluginUpdaterHandle`,
    ///    macOS `MediaKeyBridge`, and `PluginHost::shutdown()`).
    pub(crate) fn shutdown_all_for_quit(cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let (windows, aux_handles, presenter_handles) = {
            let mgr = cx.global_mut::<Self>();
            if mgr.shutting_down_app {
                return;
            }
            mgr.shutting_down_app = true;
            if let Some(account) = &mgr.account {
                account.shutdown();
            }
            if let Some((telemetry, _worker)) = mgr.telemetry.take() {
                telemetry.stop();
            }
            (
                std::mem::take(&mut mgr.windows),
                mgr.auxiliary_windows.take_all(),
                mgr.presenter_windows.take_all(),
            )
        };
        crate::instance::stop_windows_ipc_listener();

        for handle in aux_handles.into_iter().chain(presenter_handles) {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }

        // Background windows first (flush Store progress only; do not overwrite settings.conf).
        for win in windows.iter().skip(1) {
            let updated = win.handle.update(cx, |iris, window, cx| {
                crate::platform::hide_window_for_close(window);
                iris.shell_entity()
                    .update(cx, |shell, _| shell.shutdown_with_persist(false));
            });
            if updated.is_err()
                && let Some(shell) = win.shell.upgrade()
            {
                shell.update(cx, |shell, _| shell.shutdown_with_persist(false));
            }
        }

        // Focused / MRU window last (persists authoritative window_state + volume + speed).
        if let Some(mru) = windows.first() {
            let updated = mru.handle.update(cx, |iris, window, cx| {
                iris.shell_entity().update(cx, |shell, cx| {
                    shell.snapshot_window_state(window, cx);
                    crate::platform::hide_window_for_close(window);
                    shell.shutdown_with_persist(true);
                });
            });
            if updated.is_err()
                && let Some(shell) = mru.shell.upgrade()
            {
                shell.update(cx, |shell, _| shell.shutdown_with_persist(true));
            }
        }

        let mgr = cx.global_mut::<Self>();
        mgr.updater.shutdown();
        if let Some(gh) = mgr.plugin_updater.as_ref() {
            gh.shutdown();
        }
        mgr.media_keys.take();
        mgr.now_playing_owner = None;
        mgr.pending_playback_claims.clear();
        mgr.plugin_host.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use gpui::DisplayId;
    use iris_api::v2::Id as WorkbenchId;

    use super::{
        AuxiliaryWindowRegistry, MAX_TOTAL_AUXILIARY_WINDOWS, OpenReservation,
        PresenterWindowRegistry,
    };

    #[test]
    fn presenter_registry_reuses_same_display_replaces_other_display_and_fences_stale_attempts() {
        let mut reg = PresenterWindowRegistry::<u32>::default();
        let d1 = DisplayId::new(1);
        let d2 = DisplayId::new(2);

        let OpenReservation::Reserved(a1, None) = reg.begin_open(7, d1) else {
            panic!("first presenter open should reserve");
        };
        assert_eq!(reg.begin_open(7, d1), OpenReservation::AlreadyPending);
        assert!(reg.attach_in_builder(&7, a1, 101));
        assert!(!reg.attach_in_builder(&7, a1, 102));
        assert!(!reg.finish_open_ok(&7, a1, 102, false));
        assert!(reg.finish_open_ok(&7, a1, 101, true));
        assert_eq!(reg.open_handle(&7), Some(101));
        assert_eq!(reg.open_handle(&8), None);
        assert_eq!(reg.begin_open(7, d1), OpenReservation::AlreadyOpen(101));

        // Moving console to another display returns the old live handle to close and reserves a new attempt.
        let OpenReservation::Reserved(a2, Some(101)) = reg.begin_open(7, d2) else {
            panic!("changing console display should replace old handle");
        };
        assert_ne!(a1, a2);
        assert_eq!(reg.open_handle(&7), None);
        // Stale builder/error from a1 cannot disturb a2.
        assert!(!reg.attach_in_builder(&7, a1, 999));
        assert!(!reg.finish_open_err(&7, a1));

        assert!(reg.attach_in_builder(&7, a2, 202));
        assert!(reg.finish_open_ok(&7, a2, 202, true));
        assert_eq!(reg.open_handle(&7), Some(202));
        // Closing via window handle removes cleanly.
        assert_eq!(reg.remove_by_handle(|&h| h == 202), Some(7));
        assert_eq!(reg.open_handle(&7), None);
        assert_eq!(reg.remove_key(&7), None);

        // If parent exited fullscreen before open completed, `finish_open_ok` rejects and cleans slot.
        let OpenReservation::Reserved(a3, None) = reg.begin_open(7, d1) else {
            panic!("reopen after close should reserve");
        };
        assert!(reg.attach_in_builder(&7, a3, 303));
        assert!(!reg.finish_open_ok(&7, a3, 303, false));
        assert_eq!(reg.remove_key(&7), None);
    }

    #[test]
    fn auxiliary_registry_prevents_builder_steal_on_close_reopen_race() {
        let mut reg = AuxiliaryWindowRegistry::<u32>::default();
        let key = (1, WorkbenchId(7), "lyrics".to_owned());

        let Some(OpenReservation::Reserved(attempt1, _)) =
            reg.reserve_auxiliary(key.clone(), MAX_TOTAL_AUXILIARY_WINDOWS)
        else {
            panic!("first open should reserve");
        };
        assert_eq!(
            reg.reserve_auxiliary(key.clone(), MAX_TOTAL_AUXILIARY_WINDOWS),
            Some(OpenReservation::AlreadyPending)
        );

        // Parent closes pending attempt #1, then immediately reopens attempt #2.
        assert_eq!(reg.remove_key(&key), None);
        let Some(OpenReservation::Reserved(attempt2, _)) =
            reg.reserve_auxiliary(key.clone(), MAX_TOTAL_AUXILIARY_WINDOWS)
        else {
            panic!("reopen should reserve a fresh attempt");
        };
        assert_ne!(attempt1, attempt2);

        // Stale builder from attempt #1 must NOT steal attempt #2's slot.
        assert!(!reg.attach_in_builder(&key, attempt1, 101));
        assert!(!reg.finish_open_ok(&key, attempt1, 101, true));

        // Attempt #2's builder claims its slot cleanly and stays open.
        assert!(reg.attach_in_builder(&key, attempt2, 202));
        assert!(reg.finish_open_ok(&key, attempt2, 202, true));
        assert_eq!(
            reg.reserve_auxiliary(key.clone(), MAX_TOTAL_AUXILIARY_WINDOWS),
            Some(OpenReservation::AlreadyOpen(202))
        );
    }

    #[test]
    fn auxiliary_registry_prevents_stale_failure_from_orphaning_live_replacement() {
        let mut reg = AuxiliaryWindowRegistry::<u32>::default();
        let key = (1, WorkbenchId(7), "lyrics".to_owned());

        let Some(OpenReservation::Reserved(attempt1, _)) =
            reg.reserve_auxiliary(key.clone(), MAX_TOTAL_AUXILIARY_WINDOWS)
        else {
            panic!("first open should reserve");
        };
        assert_eq!(reg.remove_key(&key), None);

        let Some(OpenReservation::Reserved(attempt2, _)) =
            reg.reserve_auxiliary(key.clone(), MAX_TOTAL_AUXILIARY_WINDOWS)
        else {
            panic!("reopen should reserve");
        };
        assert!(reg.attach_in_builder(&key, attempt2, 202));
        assert!(reg.finish_open_ok(&key, attempt2, 202, true));

        // Attempt #1 now fails asynchronously: must NOT delete attempt #2's live handle!
        assert!(!reg.finish_open_err(&key, attempt1));
        assert!(reg.contains_key(&key));
        assert_eq!(
            reg.reserve_auxiliary(key.clone(), MAX_TOTAL_AUXILIARY_WINDOWS),
            Some(OpenReservation::AlreadyOpen(202))
        );

        // Closing the parent cleans up attempt #2's live handle cleanly.
        assert_eq!(reg.take_for_parent(1), vec![202]);
        assert!(!reg.contains_key(&key));
    }

    #[test]
    fn auxiliary_registry_enforces_capacity_and_cleans_up_mismatched_open() {
        let mut reg = AuxiliaryWindowRegistry::<u32>::default();
        let k1 = (1, WorkbenchId(1), "a".to_owned());
        let k2 = (1, WorkbenchId(1), "b".to_owned());

        let Some(OpenReservation::Reserved(a1, _)) = reg.reserve_auxiliary(k1.clone(), 1) else {
            panic!("expected reservation");
        };
        assert_eq!(reg.reserve_auxiliary(k2.clone(), 1), None);
        assert_eq!(
            reg.reserve_auxiliary(k1.clone(), 1),
            Some(OpenReservation::AlreadyPending)
        );
        assert!(reg.attach_in_builder(&k1, a1, 11));
        // If parent switched workbenches before completion (`still_matching == false`),
        // `finish_open_ok` removes the slot and tells caller to destroy the window.
        assert!(!reg.finish_open_ok(&k1, a1, 11, false));
        assert!(!reg.contains_key(&k1));
        let Some(OpenReservation::Reserved(a2, None)) = reg.reserve_auxiliary(k2.clone(), 1) else {
            panic!("mismatched open should release capacity");
        };
        assert!(reg.take_for_parent(1).is_empty());
        assert!(!reg.attach_in_builder(&k2, a2, 22));
    }
}
