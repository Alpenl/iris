//! Thin GPUI bridge translating [`iris_app::PluginBatchOutcome`] domain changes and
//! side effects into UI repaints, modal focus sync, and background timer tasks.

use std::time::{Duration, Instant};

use gpui::{ClipboardItem, Context, Window};
use iris_api::v2::Id;
use iris_app::{ActiveSource, DialCancelReason, PluginBatchOutcome, PluginSideEffect};
use iris_core::catalog::SidebarMode;

use super::WindowShell;
use super::actions::ToggleFullscreen;
use super::state::{BrowsePage, DirectoryPopup, InlinePluginForm};
use super::views::{plugin_outcome_non_empty, should_repaint_plugin_outcome};
use super::window_manager::{PluginLifecycleBroadcast, WindowManager};

use super::workbench_view::TrustedModal;
#[cfg(test)]
use super::workbench_view::TrustedModalKind;

#[derive(Default)]
struct PluginEffectFlags {
    dirty: bool,
    workspace_dirty: bool,
    queue_dirty: bool,
    state_dirty: bool,
    focus_reconcile: bool,
}

fn should_clear_slider_drag(
    active_drag: Option<(&str, Option<&str>)>,
    close_overlays: bool,
    has_trusted_modal: bool,
    active_plugin_modal: Option<(&str, &str)>,
    sidebar_visible: bool,
    has_sidebar_panel_for_owner: impl FnOnce(&str) -> bool,
) -> bool {
    let Some((owner_pid, drag_modal_id)) = active_drag else {
        return false;
    };
    if close_overlays || has_trusted_modal {
        return true;
    }
    if let Some(modal_id) = drag_modal_id {
        return active_plugin_modal != Some((owner_pid, modal_id));
    }
    if active_plugin_modal.is_some() || !sidebar_visible {
        return true;
    }
    !has_sidebar_panel_for_owner(owner_pid)
}

impl WindowShell {
    /// A provider picker shows panel titles; a source banner shows a settings
    /// button only while the source publishes a panel. Neither runs its timer.
    fn panel_surface_visible(&self) -> bool {
        if self.sidebar_is_visible() && self.catalog().sidebar_mode() == SidebarMode::Browse {
            return match self.effective_browse_page() {
                BrowsePage::Home | BrowsePage::PluginPanel(_) => true,
                BrowsePage::Location => {
                    matches!(self.catalog().active_source(), ActiveSource::Plugin(_))
                }
                BrowsePage::InlineForm => false,
            };
        }
        self.workbench_content_panel_visible()
    }

    pub(in crate::ui) fn is_inline_form_expecting(&self, pid: &str) -> bool {
        self.catalog_ui
            .inline_form
            .as_ref()
            .is_some_and(|f| f.plugin_id == pid)
    }

    fn is_plugin_modal_hosted_inline(&self) -> bool {
        self.native_panel_visible(SidebarMode::Browse)
            && self.effective_browse_page() == BrowsePage::InlineForm
            && self
                .plugins()
                .window()
                .active_modal()
                .is_some_and(|(pid, _)| self.is_inline_form_expecting(pid))
    }

    /// True when the active plugin modal is hosted inline inside the 浏览 sidebar
    /// instead of a floating center modal dialog.
    pub(in crate::ui) fn is_active_plugin_modal_inline(&self) -> bool {
        !self.has_host_consent() && self.is_plugin_modal_hosted_inline()
    }

    /// True when a plugin modal is open as a floating center dialog rather than hosted
    /// inline inside the Browse sidebar.
    pub(in crate::ui) fn has_floating_plugin_modal(&self) -> bool {
        self.plugins().window().active_modal().is_some() && !self.is_plugin_modal_hosted_inline()
    }

    /// Single source of truth clearing `inline_form` and restoring the Browse page
    /// (`Location` when editing the currently active plugin source, otherwise `Home`).
    fn clear_inline_plugin_form(&mut self, expected_plugin: Option<&str>) -> bool {
        if let Some(pid) = expected_plugin
            && !self.is_inline_form_expecting(pid)
        {
            return false;
        }
        self.plugin_ui.inline_form_timeout = None;
        let Some(inline) = self.catalog_ui.inline_form.take() else {
            return false;
        };
        if self.catalog_ui.browse_page == BrowsePage::InlineForm {
            let return_to_location = inline.editing_source.as_ref().is_some_and(|(sid, _)| {
                matches!(
                    self.catalog().active_source(),
                    ActiveSource::Plugin(ps)
                        if ps.plugin_id == inline.plugin_id
                            && ps.source_id == *sid
                            && expected_plugin.is_none_or(|dead| dead != inline.plugin_id)
                )
            });
            self.catalog_ui.browse_page = if return_to_location {
                BrowsePage::Location
            } else {
                BrowsePage::Home
            };
            self.catalog_ui.browse_page_gen = self.catalog().dir_generation();
        }
        true
    }

    /// Player-side navigation and overlays can only retire the player's own
    /// Browse form. A detached panel has a separate native focus tree.
    pub(in crate::ui) fn cancel_player_inline_form(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if !self.browse_panel_detached() {
            self.cancel_inline_plugin_form(window, cx);
        }
    }

    /// Check the request owner, not visibility. Closing a tab can remove Browse
    /// from the deck before this runs. Its modal must not turn into a floating one.
    pub(in crate::ui) fn cancel_inline_plugin_form(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let Some(inline) = &self.catalog_ui.inline_form else {
            return;
        };
        if self
            .plugins()
            .window()
            .active_modal()
            .is_some_and(|(pid, _)| pid == inline.plugin_id)
        {
            self.cancel_active_plugin_modal(window, cx);
        } else {
            self.clear_inline_plugin_form(None);
            self.notify_ui(cx);
        }
    }

    pub(in crate::ui) fn has_trusted_workbench_modal(&self) -> bool {
        !self.trusted_modals.is_empty() || self.workbench_ui.entry_menu.is_some()
    }

    pub(in crate::ui) fn has_trusted_modal(&self) -> bool {
        self.has_host_consent() || self.has_trusted_workbench_modal()
    }

    // Both prompts are painted above plugin forms. Leave any pending focus
    // request intact until the last covering prompt has gone away.
    pub(super) fn prompt_covers_forms(&self) -> bool {
        self.has_trusted_modal() || self.has_document_confirmation()
    }

    pub(super) fn has_active_modal(&self) -> bool {
        self.prompt_covers_forms()
            || self.overlays.palette_open
            || (self.overlays.dialog.is_some() && !self.overlays.dialog_in_settings)
            || self.has_floating_plugin_modal()
    }

    /// Single source of truth for any overlay that blocks background playback / workspace shortcuts.
    pub(super) fn has_blocking_overlay(&self) -> bool {
        self.has_active_modal()
            || self.overlays.context_menu.is_some()
            || self.overlays.popover.is_some()
            || self.app_menu_visible()
    }

    fn spawn_plugin_source_timeout(
        &self,
        plugin_id: String,
        request_id: Id,
        timeout: Duration,
        cx: &mut Context<Self>,
    ) -> gpui::Task<()> {
        let timer = cx.background_executor().timer(timeout);
        cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |this, cx| {
                let out = this.app.on_source_request_timeout(&plugin_id, request_id);
                this.apply_plugin_outcome(out, None, cx);
            });
        })
    }

    /// Drains background plugin messages (`cx.spawn_in` wakeup), auto-focusing
    /// newly opened modals and repainting only when visible UI state changed.
    pub(super) fn poll_plugins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prev_catalog_rev = self.plugins().window().catalog_revision();
        let (outcome, wb) = self.app.poll_plugins(Instant::now());
        self.apply_plugin_outcome(outcome, Some(window), cx);
        if wb.changed {
            self.apply_workbench_changes(wb, Some(window), cx);
        }
        if self.overlays.settings_open
            && self.plugins().window().catalog_revision() != prev_catalog_rev
        {
            self.notify_ui(cx);
        }
        self.try_dispatch_pending_launch_action(Some(window), cx);
    }

    /// Applies [`PluginBatchOutcome`]: drains follow-up workspace/queue/state broadcasts
    /// iteratively (preserving `window` without recursive re-reconciliation), dispatches
    /// platform/GPUI side effects in deterministic order, syncs modal focus & timers, and
    /// repaints the window once when visible UI changed.
    pub(in crate::ui) fn apply_plugin_outcome(
        &mut self,
        outcome: PluginBatchOutcome,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.receive_content_results(cx);
        let now = Instant::now();
        let mut combined_domain = iris_app::PluginDomainChanges::default();
        let mut combined_slots = iris_plugin_host::DirtySlots::default();
        let mut status_changed = false;
        let mut sidebar_plugins_visible = false;
        let mut flags = PluginEffectFlags::default();
        let mut pending = vec![outcome];

        for _ in 0..8 {
            if pending.is_empty() {
                break;
            }
            let batch = std::mem::take(&mut pending);
            for next in batch {
                if next.claimed_playback {
                    WindowManager::defer_claim_active_playback(self.window_id, cx);
                }
                let sb_vis = self.panel_surface_visible();
                sidebar_plugins_visible |= sb_vis;
                status_changed |= next.status_changed;
                combined_slots.merge(next.dirty_slots);
                combined_domain = combined_domain.merge(next.domain);

                let step_flags = self.apply_plugin_domain_phase(&next, sb_vis, cx);
                flags.dirty |= step_flags.dirty;
                flags.workspace_dirty |= step_flags.workspace_dirty;
                flags.queue_dirty |= step_flags.queue_dirty;
                flags.state_dirty |= step_flags.state_dirty;
                flags.focus_reconcile |= step_flags.focus_reconcile;

                self.apply_plugin_side_effects(next.effects, now, &mut window, &mut flags, cx);
            }
            if std::mem::take(&mut flags.workspace_dirty) {
                let out = self.app.broadcast_plugin_workspace_changed(now);
                if plugin_outcome_non_empty(&out) {
                    pending.push(out);
                }
            }
            if std::mem::take(&mut flags.queue_dirty) {
                self.clamp_playlist_focus();
                let out = self.app.broadcast_plugin_queue_changed(now);
                if plugin_outcome_non_empty(&out) {
                    pending.push(out);
                }
                if let Some(warning) = self.queue_save_warning() {
                    self.show_error_toast(warning, cx);
                }
            }
            if std::mem::take(&mut flags.state_dirty) {
                let out = self.app.broadcast_plugin_state_changed(now);
                if plugin_outcome_non_empty(&out) {
                    pending.push(out);
                }
            }
        }

        if combined_slots.panels || status_changed {
            self.sync_panels(cx);
        }
        self.schedule_next_dependency(cx);
        self.finalize_plugin_outcome(
            &combined_domain,
            combined_slots,
            status_changed,
            sidebar_plugins_visible,
            window,
            flags,
            cx,
        );
    }

    fn apply_plugin_domain_phase(
        &mut self,
        outcome: &PluginBatchOutcome,
        sidebar_plugins_visible: bool,
        cx: &mut Context<Self>,
    ) -> PluginEffectFlags {
        let d = &outcome.domain;
        let mut flags = PluginEffectFlags {
            dirty: should_repaint_plugin_outcome(
                outcome.dirty_slots,
                outcome.status_changed,
                d,
                self.dock_is_visible(),
                sidebar_plugins_visible,
            ) || outcome.dirty_slots.component
                || outcome.dirty_slots.workbench_region
                || d.workbench_region_changed,
            workspace_dirty: d.theme_changed,
            ..Default::default()
        };

        if d.close_overlays {
            if self.catalog_ui.inline_form.is_some() {
                self.overlays.close_overlays_keep_dir_popup();
            } else {
                self.close_all_overlays(None, cx);
            }
            // Host consent is rendered only by the player. When a download
            // finishes, keep Settings open, but don't let it hide the prompt.
            if d.consent_changed
                && self.has_host_consent()
                && let Some(settings) = self.settings_window
            {
                let player = self.window_handle;
                cx.defer(move |cx| {
                    if cx.active_window() == Some(settings) {
                        let _ = player.update(cx, |_, window, _| window.activate_window());
                    }
                });
            }
        }
        if d.modal_changed {
            if self.plugins().window().active_modal().is_none() {
                if self.clear_inline_plugin_form(None) {
                    flags.dirty = true;
                }
            } else if self
                .plugins()
                .window()
                .active_modal()
                .is_some_and(|(pid, _)| self.is_inline_form_expecting(pid))
            {
                self.plugin_ui.inline_form_timeout = None;
            }
        }
        if self.has_trusted_modal() || self.has_floating_plugin_modal() {
            self.overlays.close_app_menu();
            self.cancel_workbench_interactions(DialCancelReason::ModalOpened, cx);
        }
        let clear_slider_drag = should_clear_slider_drag(
            self.plugin_ui
                .active_slider_drag
                .as_ref()
                .filter(|d| d.target.panel.is_none())
                .map(|d| (d.target.plugin.as_str(), d.modal_id.as_deref())),
            d.close_overlays,
            self.has_trusted_modal(),
            self.plugins()
                .window()
                .active_modal()
                .map(|(pid, modal)| (pid, modal.id.as_str())),
            sidebar_plugins_visible,
            |owner| {
                self.displayed_panel_provider().as_deref() == Some(owner)
                    && self.plugins().window().is_ready(owner)
                    && self
                        .plugins()
                        .window()
                        .sidebar_panels()
                        .iter()
                        .any(|(pid, _)| *pid == owner)
            },
        );
        if clear_slider_drag
            || self
                .plugin_ui
                .active_slider_drag
                .as_ref()
                .is_some_and(|drag| {
                    drag.target.panel.is_some() && (d.close_overlays || self.has_active_modal())
                })
        {
            self.clear_plugin_slider_drag();
        }
        self.photo_transfer
            .sync_plugin_playback(d, self.app.plugins().scoped_released());
        if d.stream_meta_cleared {
            self.overlays.close_variants_popover();
        }
        if d.theme_changed {
            self.sync_theme_tokens(cx);
            self.reconcile_app_menu();
            self.sync_viewport_effects(cx);
        }
        if d.favorites_changed {
            self.sync_favorite_scan_handle();
            self.scan_visible_favorites(cx);
        } else if d.catalog_changed {
            self.sync_favorite_scan_handle();
            self.ensure_filmstrip_thumbnails(cx);
        }
        // Only initialize & center the keyboard cursor on the initial load of a freshly
        // reset Browse view; pagination and passive background updates clamp in place
        // without hijacking the user's scroll offset.
        if d.catalog_changed && self.catalog_ui.sidebar_kb_active {
            if Self::should_initial_sync_browse_kb_cursor(
                self.catalog().sidebar_mode(),
                d.catalog_pagination,
                self.catalog_ui.dir_focus_index,
            ) {
                self.sync_sidebar_kb_cursor(cx);
            } else {
                self.clamp_sidebar_kb_cursor();
            }
        }
        flags
    }

    fn apply_plugin_side_effects(
        &mut self,
        effects: Vec<PluginSideEffect>,
        now: Instant,
        window: &mut Option<&mut Window>,
        flags: &mut PluginEffectFlags,
        cx: &mut Context<Self>,
    ) {
        for effect in effects {
            let (loading_gen, np_update) = self.app.apply_plugin_media_side_effect(&effect, now);
            if let Some(generation) = loading_gen {
                self.schedule_loading_indicator(generation, cx);
            }
            if let Some(np) = np_update {
                self.apply_now_playing_snapshot(np, cx);
            }
            self.apply_single_plugin_effect(effect, now, window, flags, cx);
        }
    }

    fn apply_single_plugin_effect(
        &mut self,
        effect: PluginSideEffect,
        now: Instant,
        window: &mut Option<&mut Window>,
        flags: &mut PluginEffectFlags,
        cx: &mut Context<Self>,
    ) {
        match effect {
            PluginSideEffect::ShowToast { message, is_error } => {
                if is_error {
                    self.show_error_toast(message, cx);
                } else {
                    self.show_toast(message, cx);
                }
                flags.dirty = true;
            }
            PluginSideEffect::ShowOsd { message } => {
                self.show_osd(message, cx);
                flags.dirty = true;
            }
            PluginSideEffect::FocusSidebar { open, mode } => {
                self.apply_plugin_focus_sidebar(open, mode, window.as_deref_mut(), cx);
                flags.workspace_dirty = true;
                flags.dirty = true;
            }
            PluginSideEffect::OfferDependency {
                sender,
                installation,
                digest,
                dep,
            } => {
                if let Some(window) = window.as_deref_mut() {
                    let loc = self.ui_locale();
                    let prompt = window.prompt(
                        gpui::PromptLevel::Info,
                        loc.pick(
                            "查看并安装或启用配套插件？本次内容不会重发。",
                            "Review and install or enable this plugin? Text will not be resent.",
                        ),
                        Some(&format!(
                            "{sender} → {} ({})",
                            dep.id,
                            dep.github_spec.as_deref().unwrap_or_default()
                        )),
                        &[
                            gpui::PromptButton::cancel(loc.pick("取消", "Cancel")),
                            gpui::PromptButton::new(loc.pick("继续", "Continue")),
                        ],
                        cx,
                    );
                    cx.spawn(async move |weak, cx| {
                        if prompt.await.ok() == Some(1) {
                            let _ = weak.update(cx, |this, cx| {
                                if this.plugins().plugin_identity(&sender)
                                    == Some((installation.as_str(), digest))
                                {
                                    this.process_dependency(*dep, cx);
                                }
                            });
                        }
                    })
                    .detach();
                }
            }
            PluginSideEffect::ConfirmDelivery {
                id,
                sender,
                receiver,
                contract,
                bytes,
            } => {
                let loc = self.ui_locale();
                let title = if receiver.is_none() {
                    loc.pick(
                        "允许本次追加文本到通用笔记？",
                        "Append this text to general notes once?",
                    )
                } else {
                    loc.pick(
                        "允许这两个插件在本窗口传送文本？",
                        "Allow text delivery between these plugins in this window?",
                    )
                };
                let receiver = receiver
                    .as_deref()
                    .unwrap_or(loc.pick("本体通用笔记", "Iris general notes"));
                let prompt = window.as_deref_mut().map(|window| {
                    window.prompt(
                        gpui::PromptLevel::Warning,
                        title,
                        Some(&format!(
                            "{sender} → {receiver}\n{contract} · UTF-8 · {bytes} B"
                        )),
                        &[
                            gpui::PromptButton::cancel(loc.pick("拒绝", "Deny")),
                            gpui::PromptButton::new(loc.pick("允许", "Allow")),
                        ],
                        cx,
                    )
                });
                cx.spawn(async move |weak, cx| {
                    let approved = match prompt {
                        Some(p) => p.await.ok() == Some(1),
                        None => false,
                    };
                    let _ = weak.update(cx, |this, cx| {
                        let out = this.app.plugins_mut().confirm_delivery(
                            id,
                            approved,
                            Self::append_general_note,
                        );
                        this.apply_plugin_outcome(out, None, cx);
                    });
                })
                .detach();
            }
            PluginSideEffect::DeliveryTimeout(id) => {
                let timer = cx.background_executor().timer(Duration::from_secs(15));
                cx.spawn(async move |weak, cx| {
                    timer.await;
                    let _ = weak.update(cx, |this, _| this.app.plugins_mut().expire_delivery(id));
                })
                .detach();
            }
            PluginSideEffect::CopyToClipboard { text } => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            PluginSideEffect::SetAlwaysOnTop { enabled } => {
                if let Some(wb) = self.app.workbench_mut().set_always_on_top(enabled) {
                    self.apply_workbench_changes(wb, window.as_deref_mut(), cx);
                }
                flags.workspace_dirty = true;
                flags.dirty = true;
            }
            PluginSideEffect::QueueRemove { .. }
            | PluginSideEffect::QueueClear
            | PluginSideEffect::QueuePlayIndex { .. }
            | PluginSideEffect::SetQueueOrder { .. }
            | PluginSideEffect::QueueAdd { .. } => {
                self.apply_plugin_queue_effect(effect, window.as_deref_mut(), flags, cx);
            }
            PluginSideEffect::OpenSourceEntry {
                start,
                plugin_id,
                source_id,
                entry_id,
                variant,
                title,
            } => {
                self.open_plugin_item(
                    iris_app::ResolveEntryParams {
                        plugin_id: &plugin_id,
                        source_id: &source_id,
                        entry_id: &entry_id,
                        title,
                        variant,
                    },
                    None,
                    start,
                    cx,
                );
                flags.dirty = true;
            }
            PluginSideEffect::OpenSourceFolder {
                plugin_id,
                source_id,
                folder_id,
            } => {
                self.browse_plugin_source(&plugin_id, &source_id, folder_id, None, None, cx);
                self.set_sidebar_mode(SidebarMode::Browse, cx);
                flags.workspace_dirty = true;
                flags.dirty = true;
            }
            PluginSideEffect::SwitchVariant { variant_id } => {
                self.switch_stream_variant(&variant_id, cx);
                flags.dirty = true;
            }
            PluginSideEffect::StepMedia { delta, wrap } => {
                self.step(delta, wrap, cx);
                flags.dirty = true;
            }
            PluginSideEffect::RefreshSource {
                plugin_id,
                source_id,
            } => {
                self.reload_plugin_source(&plugin_id, &source_id, cx);
                let ids: Vec<_> = self
                    .plugins()
                    .catalog_visits
                    .ordered_visits()
                    .into_iter()
                    .filter(|v| v.plugin_id == plugin_id && v.source_id == source_id)
                    .map(|v| v.visit_id)
                    .collect();
                for id in ids {
                    if self.app.plugins_mut().catalog_visits.prepare_refresh(id) {
                        self.browse_workbench_visit(id, None, cx);
                    }
                }
                flags.dirty = true;
            }
            PluginSideEffect::TakeScreenshot { allow_clipboard } => {
                self.on_player_window(window.as_deref_mut(), cx, move |this, w, cx| {
                    this.capture_screenshot(allow_clipboard, w, cx);
                });
                flags.dirty = true;
            }
            PluginSideEffect::ToggleFullscreen => {
                self.on_player_window(window.as_deref_mut(), cx, |this, w, cx| {
                    this.toggle_fullscreen(&ToggleFullscreen, w, cx);
                });
                flags.dirty = true;
            }
            PluginSideEffect::OpenExternalUrl(url) => {
                cx.open_url(&url);
            }
            PluginSideEffect::ScheduleBrowseTimeout {
                plugin_id,
                request_id,
                timeout,
            } => {
                let task = self.spawn_plugin_source_timeout(plugin_id, request_id, timeout, cx);
                self.plugin_ui.browse_timeouts.insert(request_id, task);
            }
            PluginSideEffect::ScheduleResolveTimeout {
                plugin_id,
                request_id,
                timeout,
            } => {
                self.plugin_ui.resolve_timeout =
                    Some(self.spawn_plugin_source_timeout(plugin_id, request_id, timeout, cx));
            }
            PluginSideEffect::MediaResolveStarted
            | PluginSideEffect::MediaLoadCancelled
            | PluginSideEffect::MediaOpenSucceeded
            | PluginSideEffect::MediaOpenFailed { .. }
            | PluginSideEffect::PlaybackStopped => {
                self.apply_plugin_media_lifecycle_effect(effect, flags, cx);
            }
            PluginSideEffect::ScheduleOverlayWake { delay } => {
                arm_overlay_wake(&mut self.plugin_ui.overlay_wake, || {
                    let timer = cx.background_executor().timer(delay);
                    cx.spawn(async move |this, cx| {
                        timer.await;
                        let _ = this.update(cx, |this, cx| {
                            this.plugin_ui.overlay_wake = None;
                            this.step_timed_overlay_frame(cx);
                        });
                    })
                });
            }
            PluginSideEffect::ClearOverlayWake => {
                self.plugin_ui.overlay_wake = None;
            }
            PluginSideEffect::ClearOwnerGlyphs(owner) => {
                self.plugin_ui.glyphs.clear_owner(&owner);
                self.plugin_ui.inline_svgs.evict_owner(&owner);
            }
            PluginSideEffect::ClearAllGlyphs => {
                self.plugin_ui.glyphs.clear();
            }
            PluginSideEffect::ResetSourceThumbnails => {
                self.plugin_ui.thumbnails.reset_source_entries();
            }
            PluginSideEffect::ResetThumbnails => {
                self.plugin_ui.thumbnails.reset();
            }
            PluginSideEffect::PluginUninstalled(pid) => {
                self.clear_plugin_sidebar_runtime(&pid);
                self.clear_plugin_workbench_pending(&pid);
                if self.overlays.plugin_detail.as_deref() == Some(pid.as_str()) {
                    self.overlays.plugin_detail = None;
                    self.overlays.reset_settings_scroll();
                }
                let wid = self.window_id;
                cx.defer(move |cx| {
                    WindowManager::broadcast_plugin_lifecycle(
                        wid,
                        PluginLifecycleBroadcast::Uninstalled(pid),
                        cx,
                    );
                });
            }
            PluginSideEffect::ActivatePluginPreset {
                plugin_id,
                installation,
                digest,
                active,
            } => {
                let win_size = self.current_window_size_for_preset(window.as_deref());
                let peers = WindowManager::peer_preset_streams(self.window_id, cx);
                if let Some(switch_out) = self.app.apply_plugin_preset_request(
                    &plugin_id,
                    (&installation, digest),
                    active,
                    &peers,
                    win_size,
                    now,
                ) {
                    let loc = self.ui_locale();
                    let name = self
                        .app
                        .find_preset(&switch_out.active_preset_id)
                        .map(|p| super::strings::presets::preset_display_name(loc, &p))
                        .unwrap_or_else(|| switch_out.active_preset_name.clone());
                    self.apply_preset_switch_outcome(
                        switch_out,
                        window.as_deref_mut(),
                        cx,
                        Some(super::strings::presets::switched_toast(loc, &name)),
                    );
                    flags.dirty = true;
                }
            }
            PluginSideEffect::AutomationConflict {
                key,
                request,
                active_owner,
                challenger,
            } => {
                if self.app.playback().pending_automation_id(key) != Some(request) {
                    return;
                }
                let notice = iris_app::i18n::automation_conflict_notice(
                    self.ui_locale(),
                    key,
                    &active_owner,
                    &challenger,
                );
                self.trusted_modals.push(TrustedModal::AutomationConflict {
                    key,
                    request,
                    active_owner,
                    challenger,
                });
                self.show_toast(notice, cx);
                flags.focus_reconcile = true;
                flags.dirty = true;
            }
            PluginSideEffect::SubtitleTranslationStarted { track_id, .. } => {
                log::info!("subtitle translation started for track {track_id}");
                flags.dirty = true;
            }
        }
    }

    fn apply_plugin_focus_sidebar(
        &mut self,
        open: Option<bool>,
        mode: Option<SidebarMode>,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if let Some(mode) = mode {
            if open != Some(false) && mode != SidebarMode::Browse {
                self.cancel_player_inline_form(window.as_deref_mut(), cx);
                self.clear_plugin_slider_drag();
            }
            self.app.catalog_mut().set_sidebar_mode(mode);
        }
        if open == Some(false) {
            self.cancel_edge_hover_dwell();
            self.overlays.dir_popup = DirectoryPopup::Hidden;
            if !self.is_fullscreen()
                && let Some(wb) = self.app.workbench_mut().set_docked_directory_open(false)
            {
                self.apply_workbench_changes(wb, window.as_deref_mut(), cx);
            }
            self.on_sidebar_hidden(window, cx);
        } else if open == Some(true) || mode.is_some() {
            self.cancel_edge_hover_dwell();
            if mode.is_none() && !self.sidebar_is_visible() {
                self.app.apply_default_sidebar_mode_on_open();
            }
            if self.opens_sidebar_as_overlay() {
                self.overlays.dir_popup = DirectoryPopup::Manual;
                self.wake_cursor(cx);
            } else {
                self.overlays.dir_popup = DirectoryPopup::Hidden;
                if let Some(wb) = self.app.workbench_mut().set_docked_directory_open(true) {
                    self.apply_workbench_changes(wb, window, cx);
                }
            }
            self.focus_native_panel(self.catalog().sidebar_mode(), cx);
        }
    }

    fn apply_plugin_queue_effect(
        &mut self,
        effect: PluginSideEffect,
        window: Option<&mut Window>,
        flags: &mut PluginEffectFlags,
        cx: &mut Context<Self>,
    ) {
        use iris_app::sidebar_pages::PlaylistEdit;
        match effect {
            PluginSideEffect::QueueRemove { revision, index }
            | PluginSideEffect::QueuePlayIndex { revision, index } => {
                let edit = if matches!(effect, PluginSideEffect::QueueRemove { .. }) {
                    PlaylistEdit::Remove
                } else {
                    PlaylistEdit::Play
                };
                let key = self.app.playlist_view().queue_target(revision, index);
                if key.is_some_and(|key| self.activate_playlist_row(&key, edit, cx)) {
                    flags.queue_dirty = true;
                    flags.dirty = true;
                }
            }
            PluginSideEffect::QueueClear => {
                self.app.clear_queue();
                flags.queue_dirty = true;
                flags.dirty = true;
            }
            PluginSideEffect::SetQueueOrder { order } => {
                let wb = self.app.set_queue_order(order);
                self.apply_workbench_changes(wb, window, cx);
                flags.queue_dirty = true;
                flags.state_dirty = true;
                flags.dirty = true;
            }
            PluginSideEffect::QueueAdd { items, play_next } => {
                if !self.app.apply_plugin_queue_add(items, play_next) {
                    return;
                }
                flags.queue_dirty = true;
                flags.dirty = true;
            }
            _ => unreachable!("non-queue plugin side effect"),
        }
    }

    fn apply_plugin_media_lifecycle_effect(
        &mut self,
        effect: PluginSideEffect,
        flags: &mut PluginEffectFlags,
        cx: &mut Context<Self>,
    ) {
        match effect {
            PluginSideEffect::MediaResolveStarted => {
                self.catalog_ui.remote_load = None;
                self.sleep_preventer
                    .set_active(self.app.playback().should_prevent_sleep());
                flags.dirty = true;
            }
            PluginSideEffect::MediaLoadCancelled => {
                self.plugin_ui.resolve_timeout = None;
                flags.dirty = true;
            }
            PluginSideEffect::MediaOpenSucceeded => {
                self.plugin_ui.resolve_timeout = None;
                self.plugin_ui.reset_marker_page();
                self.catalog_ui.remote_load = None;
                self.overlays.close_menus();
                self.active_mut().image.reset();
                self.on_media_opened_ui(cx);
                flags.dirty = true;
            }
            PluginSideEffect::MediaOpenFailed { .. } => {
                self.plugin_ui.resolve_timeout = None;
                self.catalog_ui.remote_load = None;
                self.overlays.close_menus();
                self.video_preview.clear_hover();
                self.on_media_open_failed_ui(cx);
                flags.dirty = true;
            }
            PluginSideEffect::PlaybackStopped => {
                if self.on_playback_stopped_ui(cx) {
                    flags.focus_reconcile = true;
                }
                cx.defer(WindowManager::maybe_flush_deferred_github_updates);
                flags.dirty = true;
            }
            _ => unreachable!("non-media-lifecycle plugin side effect"),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finalize_plugin_outcome(
        &mut self,
        d: &iris_app::PluginDomainChanges,
        dirty_slots: iris_plugin_host::DirtySlots,
        status_changed: bool,
        sidebar_plugins_visible: bool,
        mut window: Option<&mut Window>,
        mut flags: PluginEffectFlags,
        cx: &mut Context<Self>,
    ) {
        self.plugin_ui
            .browse_timeouts
            .retain(|id, _| self.app.plugins().is_browse_pending(*id));
        if !self.plugins().has_pending_resolve() {
            self.plugin_ui.resolve_timeout = None;
        }
        if self
            .trusted_modals
            .retain_pending_conflicts(|key| self.app.playback().pending_automation_id(key))
        {
            flags.focus_reconcile = true;
            flags.dirty = true;
        }
        if dirty_slots.preset || status_changed || d.uninstalled_changed || d.presets_changed {
            self.reconcile_plugin_presets(window.as_deref_mut(), cx);
        }
        if status_changed && self.app.active_custom_workbench().is_some() {
            self.sync_custom_workbench_assets(cx);
        }
        if status_changed || d.uninstalled_changed {
            self.reconcile_tool_choices();
            self.reconcile_plugin_workbench_pending(None);
            if let Some(pid) = self
                .catalog_ui
                .inline_form
                .as_ref()
                .map(|f| f.plugin_id.clone())
                && !self.is_plugin_enabled_live(&pid)
                && self.clear_inline_plugin_form(Some(&pid))
            {
                flags.dirty = true;
                flags.focus_reconcile = true;
            }
        }
        let mut workbench_exited = false;
        if dirty_slots.workbench_region
            || d.workbench_region_changed
            || status_changed
            || d.uninstalled_changed
        {
            workbench_exited = self.reconcile_custom_workbench_ui(window.as_deref_mut(), cx);
            flags.dirty |= workbench_exited;
            flags.focus_reconcile |= workbench_exited;
        }
        if status_changed || dirty_slots.sidebar || dirty_slots.modal || d.modal_changed {
            self.prune_inline_svgs();
        }

        let needs_modal_sync = self.plugins().modal().focus_pending() || d.consent_changed;
        // A deferred modal dismissal or workbench teardown may be consumed by a later poll.
        let needs_focus_reconcile = self.chrome.pending_focus_reconcile
            || dirty_slots.panels
            || flags.focus_reconcile
            || workbench_exited
            || needs_modal_sync
            || d.modal_changed
            || d.close_overlays
            || (dirty_slots.sidebar && sidebar_plugins_visible)
            || d.stream_meta_cleared;
        if let Some(window) = window {
            self.chrome.pending_focus_reconcile = false;
            if needs_modal_sync {
                self.sync_plugin_modal_focus(window, cx);
            }
            if needs_focus_reconcile {
                self.reconcile_input_focus(window, cx);
            }
        } else if needs_focus_reconcile {
            self.chrome.pending_focus_reconcile = true;
            flags.dirty = true;
        }
        if (d.modal_changed || d.consent_changed || d.close_overlays)
            && !self.has_blocking_overlay()
        {
            self.wake_cursor(cx);
        }
        self.sync_view_timer(cx);
        if flags.dirty {
            self.notify_ui(cx);
        }
    }

    pub(in crate::ui) fn broadcast_workspace_changed_now(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.broadcast_plugin_workspace_changed(Instant::now());
        if plugin_outcome_non_empty(&out) {
            self.apply_plugin_outcome(out, window, cx);
        }
    }

    pub(in crate::ui) fn broadcast_queue_changed_now(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.broadcast_plugin_queue_changed(Instant::now());
        if plugin_outcome_non_empty(&out) {
            self.apply_plugin_outcome(out, window, cx);
        }
    }

    pub(in crate::ui) fn plugin_modal_draft_changed(&mut self) {
        self.app.plugins_mut().modal_mut().on_edit();
        let Some((pid, modal)) = self.app.plugins().window().active_modal() else {
            return;
        };
        if self.text_inputs.reconcile_modal_input(pid, modal, false) {
            self.text_inputs.reveal_modal_input(pid, modal);
        }
    }

    pub(super) fn sync_plugin_modal_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompt_covers_forms() {
            self.overlays.close_app_menu();
            return;
        }
        if !self.app.plugins_mut().modal_mut().take_focus_pending() {
            return;
        }
        let refreshing = self
            .plugins()
            .window()
            .active_modal()
            .is_some_and(|(pid, modal)| self.text_inputs.is_current_modal(pid, modal));
        let focus_field = match self.plugins().window().active_modal() {
            Some(_) if refreshing => {
                // Refreshing an existing inline form must not close a newer menu
                // or promote the sidebar's first field over the current input.
                if !self.text_inputs.form_focus.is_focused(window) {
                    self.text_inputs.clear_form_key_here(window);
                }
                None
            }
            Some((pid, _)) if self.is_inline_form_expecting(pid) => {
                self.overlays.close_overlays_keep_dir_popup();
                self.app.catalog_mut().set_sidebar_mode(SidebarMode::Browse);
                self.catalog_ui.browse_page = BrowsePage::InlineForm;
                self.catalog_ui.browse_page_gen = self.catalog().dir_generation();
                self.catalog_ui
                    .inline_form
                    .as_mut()
                    .and_then(|f| f.focus_field.take())
            }
            Some(_) => {
                self.begin_overlay_focus(window, cx);
                self.close_all_overlays(Some(window), cx);
                None
            }
            None => None,
        };
        let modal = self.app.plugins().window().active_modal();
        if let Some((pid, _)) = modal {
            self.text_inputs.bind_text_area_owner(
                pid,
                self.app
                    .plugins()
                    .window()
                    .content_owner(pid)
                    .as_deref()
                    .unwrap_or_default(),
            );
        }
        let mut focus_input = self.text_inputs.sync_plugin_modal(modal);
        // Plugin discovery can refresh an empty modal slot while another field is active.
        // Drop stale fields above and let reconcile_input_focus handle dismissal.
        let Some((pid, modal)) = modal else {
            return;
        };
        if let Some(field_id) = focus_field {
            let key = format!("modal:{pid}:{}:{field_id}", modal.id);
            if self
                .text_inputs
                .modal_has_visible_input_key(pid, modal, &key)
                && self.text_inputs.form_fields.contains_key(&key)
            {
                self.text_inputs.select_form(key, None);
                focus_input = true;
            }
        }
        let owns_focus = self.text_inputs.form_focused_here(window)
            || (self.has_floating_plugin_modal()
                && self.text_inputs.overlay_focus.is_focused(window));
        if focus_input
            && (!refreshing || owns_focus)
            && self
                .text_inputs
                .active_form_key()
                .is_some_and(|key| self.is_form_key_visible(key))
        {
            self.text_inputs.focus_active_form(window, cx);
            self.text_inputs.reveal_modal_input(pid, modal);
        }
    }

    /// Sends `ModalSubmit` with an optional secondary action ID (`None` for the primary submit),
    /// keeping the modal open and preserving user-entered `modal:*` fields until the plugin replies.
    pub(super) fn submit_active_plugin_modal(
        &mut self,
        action: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text_inputs = &self.text_inputs;
        let out = self.app.submit_active_plugin_modal(
            action,
            |pid, modal| text_inputs.collect_modal_values(pid, modal),
            Instant::now(),
        );
        self.apply_plugin_outcome(out, Some(window), cx);
    }

    fn finish_inline_form_request(
        &mut self,
        plugin_id: &str,
        had_error_toast: bool,
        cx: &mut Context<Self>,
    ) {
        if self.plugins().window().active_modal().is_some() {
            self.plugin_ui.inline_form_timeout = None;
            return;
        }
        if had_error_toast || self.app.is_safe_mode() || !self.is_plugin_enabled_live(plugin_id) {
            if self.clear_inline_plugin_form(Some(plugin_id)) {
                self.notify_ui(cx);
            }
            return;
        }
        let pid = plugin_id.to_owned();
        let timer = cx.background_executor().timer(Duration::from_secs(5));
        self.plugin_ui.inline_form_timeout = Some(cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |this, cx| {
                this.plugin_ui.inline_form_timeout = None;
                if this.is_inline_form_expecting(&pid)
                    && this.plugins().window().active_modal().is_none()
                    && !this.plugins().is_plugin_attaching_or_loading(&pid)
                    && this.clear_inline_plugin_form(Some(&pid))
                {
                    this.notify_ui(cx);
                }
            });
        }));
    }

    /// Opens a plugin's add-location command as an inline 浏览 sidebar form.
    pub(in crate::ui) fn open_inline_source_add(
        &mut self,
        plugin_id: &str,
        command_id: &str,
        add_label: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.plugins().window().active_modal().is_some() {
            self.cancel_active_plugin_modal(Some(window), cx);
        }
        if self.app.is_safe_mode() || !self.is_plugin_enabled_live(plugin_id) {
            self.invoke_plugin_command(plugin_id, command_id, window, cx);
            return;
        }
        self.catalog_ui.inline_form = Some(InlinePluginForm {
            plugin_id: plugin_id.to_owned(),
            editing_source: None,
            add_label: add_label.into(),
            focus_field: None,
        });
        self.show_browse_page(BrowsePage::InlineForm, cx);
        let out = self
            .app
            .invoke_plugin_command(plugin_id, command_id, Instant::now());
        let had_error = out
            .effects
            .iter()
            .any(|e| matches!(e, PluginSideEffect::ShowToast { is_error: true, .. }));
        self.apply_plugin_outcome(out, Some(window), cx);
        self.finish_inline_form_request(plugin_id, had_error, cx);
    }

    /// Opens a plugin location's Configure form inline inside the 浏览 sidebar,
    /// optionally focusing a specific field (such as `"secret"` from `更新密码`).
    pub(in crate::ui) fn open_inline_source_edit(
        &mut self,
        plugin_id: &str,
        source_id: &str,
        source_name: &str,
        focus_field: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.plugins().window().active_modal().is_some() {
            self.cancel_active_plugin_modal(Some(window), cx);
        }
        if self.app.is_safe_mode() || !self.is_plugin_enabled_live(plugin_id) {
            self.manage_plugin_source(
                plugin_id,
                source_id,
                iris_api::SourceManageAction::Configure,
                window,
                cx,
            );
            return;
        }
        self.catalog_ui.inline_form = Some(InlinePluginForm {
            plugin_id: plugin_id.to_owned(),
            editing_source: Some((source_id.to_owned(), source_name.to_owned())),
            add_label: source_name.to_owned(),
            focus_field: focus_field.map(str::to_owned),
        });
        self.show_browse_page(BrowsePage::InlineForm, cx);
        let out = self.app.manage_plugin_source(
            plugin_id,
            source_id,
            iris_api::SourceManageAction::Configure,
            Instant::now(),
        );
        let had_error = out
            .effects
            .iter()
            .any(|e| matches!(e, PluginSideEffect::ShowToast { is_error: true, .. }));
        self.apply_plugin_outcome(out, Some(window), cx);
        self.finish_inline_form_request(plugin_id, had_error, cx);
        self.notify_ui(cx);
    }

    /// Unconditionally dismisses the active plugin modal (`Esc` / Cancel / scrim click),
    /// clears `modal:*` fields, and notifies the plugin via `ModalCancel`.
    pub(super) fn cancel_active_plugin_modal(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let had_inline = self.clear_inline_plugin_form(None);
        let Some(out) = self.app.cancel_active_plugin_modal(Instant::now()) else {
            if had_inline {
                self.notify_ui(cx);
            }
            return;
        };
        if self
            .plugin_ui
            .active_slider_drag
            .as_ref()
            .is_some_and(|d| d.modal_id.is_some())
        {
            self.clear_plugin_slider_drag();
        }
        self.text_inputs.clear_modal_fields();
        self.apply_plugin_outcome(out, window, cx);
        self.wake_cursor(cx);
        self.notify_ui(cx);
    }

    pub(super) fn invoke_plugin_command(
        &mut self,
        plugin_id: &str,
        command_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self
            .app
            .invoke_plugin_command(plugin_id, command_id, Instant::now());
        self.apply_plugin_outcome(out, Some(window), cx);
    }

    pub(super) fn invoke_plugin_widget_action(
        &mut self,
        plugin_id: &str,
        action_id: &str,
        value: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self
            .app
            .invoke_plugin_widget_action(plugin_id, action_id, value, Instant::now());
        self.apply_plugin_outcome(out, Some(window), cx);
    }

    pub(super) fn invoke_plugin_action(
        &mut self,
        plugin_id: &str,
        action_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.invoke_plugin_widget_action(plugin_id, action_id, None, window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn invoke_plugin_source_entry_action(
        &mut self,
        plugin_id: &str,
        source_id: &str,
        folder_id: Option<String>,
        entry_id: &str,
        action_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.invoke_plugin_source_entry_action(
            plugin_id,
            source_id,
            folder_id,
            entry_id,
            action_id,
            Instant::now(),
        );
        self.apply_plugin_outcome(out, Some(window), cx);
    }

    pub(super) fn clear_plugin_sidebar_runtime(&mut self, id: &str) {
        self.text_inputs.clear_plugin_sidebar_fields(id);
        self.plugin_ui.inline_svgs.evict_owner(id);
        self.plugin_ui.prune_plugin(id);
        self.clear_inline_plugin_form(Some(id));
        if matches!(&self.catalog_ui.browse_page, BrowsePage::PluginPanel(pid) if pid == id) {
            self.catalog_ui.browse_page = BrowsePage::Home;
            self.catalog_ui.browse_page_gen = self.catalog().dir_generation();
        }
        if self
            .plugin_ui
            .active_slider_drag
            .as_ref()
            .is_some_and(|d| d.modal_id.is_none() && d.target.plugin == id)
        {
            self.clear_plugin_slider_drag();
        }
    }

    pub(super) fn is_plugin_enabled_live(&self, plugin_id: &str) -> bool {
        let disabled_in_prefs = self
            .app
            .settings()
            .disabled_plugins
            .iter()
            .any(|d| d == plugin_id);
        !disabled_in_prefs
            && self
                .app
                .plugins()
                .list()
                .iter()
                .any(|info| info.id == plugin_id && is_plugin_info_live(info))
    }

    pub(in crate::ui) fn resolve_pending_automation_conflict(
        &mut self,
        key: iris_core::ownership::ControlledStateKey,
        request: u64,
        winner: iris_core::ownership::AutomationOwner,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.trusted_modals.top(), Some(TrustedModal::AutomationConflict {key: k,request:r,..}) if *k==key && *r==request)
        {
            return;
        }
        self.trusted_modals.take_automation_conflict();
        if let Err(error) = self.app.resolve_automation_conflict(key, request, winner) {
            self.show_error_toast(
                iris_app::i18n::player_action_error_label(self.ui_locale(), &error).to_owned(),
                cx,
            );
        }
        self.reconcile_input_focus(window, cx);
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn confirm_pending_automation_conflict(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(TrustedModal::AutomationConflict {
            key,
            request,
            challenger,
            ..
        }) = self.trusted_modals.top()
        {
            self.resolve_pending_automation_conflict(
                *key,
                *request,
                challenger.clone(),
                window,
                cx,
            );
        }
    }

    pub(in crate::ui) fn cancel_pending_automation_conflict(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((key, request, _)) = self.trusted_modals.take_automation_conflict() {
            self.app
                .playback_mut()
                .cancel_automation_conflict(key, request);
            self.reconcile_input_focus(window, cx);
            self.notify_ui(cx);
        }
    }

    fn clear_plugin_workbench_pending(&mut self, plugin_id: &str) {
        self.app
            .plugins_mut()
            .catalog_visits
            .clear_for_plugin(plugin_id);
        if let Some(prompt) = self.trusted_modals.prune_for_plugin(|pid| pid != plugin_id) {
            self.app.cancel_preset_switch(&prompt);
        }
    }

    fn reconcile_plugin_workbench_pending(&mut self, enabled_ids: Option<&[String]>) {
        let live_plugins: Vec<(String, Option<[u8; 32]>)> = self
            .app
            .plugins()
            .list()
            .iter()
            .filter(|info| {
                is_plugin_info_live(info)
                    && !self
                        .app
                        .settings()
                        .disabled_plugins
                        .iter()
                        .any(|d| d == &info.id)
                    && enabled_ids.is_none_or(|ids| ids.iter().any(|id| id == &info.id))
            })
            .map(|info| {
                (
                    info.id.clone(),
                    info.installed.as_ref().map(|inst| inst.digest),
                )
            })
            .collect();
        if let Some(prompt) = self
            .trusted_modals
            .prune_for_plugin(|pid| live_plugins.iter().any(|(id, _)| id == pid))
        {
            self.app.cancel_preset_switch(&prompt);
        }
        let plugins = self.app.plugins();
        self.trusted_modals.retain_matching_identities(
            |pid, digest| {
                live_plugins
                    .iter()
                    .any(|(id, live_digest)| id == pid && *live_digest == Some(digest))
            },
            |pid, inst_id, digest| plugins.plugin_identity(pid) == Some((inst_id, digest)),
        );
    }

    pub(in crate::ui) fn browse_workbench_visit(
        &mut self,
        visit: u64,
        cursor: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let out = self
            .app
            .browse_workbench_visit(visit, cursor, Instant::now());
        self.apply_plugin_outcome(out, None, cx);
    }

    /// Reconciles active custom workbench UI resources with [`AppModel::reconcile_custom_workbench`]:
    /// auto-tears down scoped asset leases, child auxiliary windows, and hidden native surfaces
    /// whenever the workbench plugin becomes disabled, uninstalled, updated, or fault-suspended,
    /// surfacing at most one fault notice without blocking the window.
    pub(in crate::ui) fn reconcile_custom_workbench_ui(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        let exit = self.app.reconcile_custom_workbench();
        let active_missing = self.app.active_custom_workbench().is_none();
        let had_ui_state = self.workbench_assets.is_some()
            || self.active().is_hidden_for_workbench()
            || self.workbench_ui.last_pre_enter_normal_size.is_some()
            || self.workbench_ui.entry_menu.is_some()
            || self.app.last_workbench_fault_notice().is_some();

        if let Some(wb) = self.app.active_custom_workbench() {
            self.workbench_ui.last_pre_enter_normal_size = wb.pre_enter_normal_size;
            if self.workbench_assets.is_none() {
                self.sync_custom_workbench_assets(cx);
            }
            return false;
        }

        if exit.is_none() && !(active_missing && had_ui_state) {
            return false;
        }

        let restore_size = exit
            .as_ref()
            .and_then(|e| e.restore_normal_size)
            .or(self.workbench_ui.last_pre_enter_normal_size);
        let fault_notice = exit
            .and_then(|e| e.fault_notice)
            .or_else(|| self.app.last_workbench_fault_notice().map(str::to_owned));

        let mut player_window = window.filter(|w| self.is_player_window(w));
        self.teardown_custom_workbench_ui(false, restore_size, player_window.as_deref_mut(), cx);
        if let Some(notice) = fault_notice {
            self.app.clear_workbench_fault_notice();
            self.show_error_toast(notice, cx);
        }
        if let Some(w) = player_window {
            self.reconcile_input_focus(w, cx);
        } else {
            self.chrome.pending_focus_reconcile = true;
        }
        true
    }

    pub(super) fn schedule_next_dependency(&self, cx: &mut Context<Self>) {
        if self.plugins().dependency_ready() {
            let weak = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = weak.update(cx, |this, cx| {
                    if let Some(dep) = this.app.plugins_mut().next_dependency() {
                        this.process_dependency(dep, cx);
                    }
                });
            });
        }
    }

    pub(in crate::ui) fn process_dependency(
        &mut self,
        dep: iris_api::v2::PluginDependency,
        cx: &mut Context<Self>,
    ) {
        let info = self.plugins().list().iter().find(|i| i.id == dep.id);
        match iris_app::dependency_status(&dep, info) {
            iris_app::DependencyStatus::Disabled => {
                self.toggle_plugin_enabled(&dep.id, true, cx);
                return;
            }
            iris_app::DependencyStatus::Missing
            | iris_app::DependencyStatus::Outdated { pinned: false } => {
                match self.app.plugins_mut().download_dependency(dep) {
                    Ok(out) => {
                        let wid = self.window_id;
                        self.apply_plugin_outcome(out, None, cx);
                        cx.defer(move |cx| WindowManager::broadcast_github_mirror(wid, cx));
                        return;
                    }
                    Err(e) => self.show_error_toast(e, cx),
                }
            }
            _ => {}
        }
        self.schedule_next_dependency(cx);
    }

    pub(super) fn toggle_plugin_enabled(
        &mut self,
        id: &str,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if !enabled {
            self.clear_plugin_sidebar_runtime(id);
            self.clear_plugin_workbench_pending(id);
        }
        let (out, wb) = self.app.toggle_plugin_enabled(id, enabled, Instant::now());
        self.apply_plugin_outcome(out, None, cx);
        self.apply_workbench_changes(wb, None, cx);
        self.reconcile_plugin_presets(None, cx);
        self.reconcile_custom_workbench_ui(None, cx);
        if !enabled {
            let wid = self.window_id;
            let pid = id.to_owned();
            cx.defer(move |cx| {
                WindowManager::broadcast_plugin_lifecycle(
                    wid,
                    PluginLifecycleBroadcast::Disabled(pid),
                    cx,
                );
            });
        }
        self.notify_ui(cx);
    }

    pub(super) fn uninstall_plugin(&mut self, id: &str, keep_data: bool, cx: &mut Context<Self>) {
        let out = self.app.uninstall_plugin(id, keep_data, Instant::now());
        self.apply_plugin_outcome(out, None, cx);
    }

    fn prune_removed_plugin_ui_state(&mut self, enabled_ids: &[String]) {
        let is_enabled = |pid: &str| enabled_ids.iter().any(|id| id == pid);
        self.clear_plugin_slider_drag();
        self.plugin_ui.inline_svgs.clear_all();
        self.plugin_ui.retain_plugins(is_enabled);
        if matches!(&self.catalog_ui.browse_page, BrowsePage::PluginPanel(pid) if !is_enabled(pid))
        {
            self.catalog_ui.browse_page = BrowsePage::Home;
            self.catalog_ui.browse_page_gen = self.catalog().dir_generation();
        }
        self.reconcile_plugin_workbench_pending(Some(enabled_ids));
        self.text_inputs.retain_enabled_sidebar_fields(is_enabled);
    }

    fn clear_missing_plugin_detail(&mut self) {
        if self
            .overlays
            .plugin_detail
            .as_deref()
            .is_some_and(|id| !self.app.plugins().list().iter().any(|info| info.id == id))
        {
            self.overlays.plugin_detail = None;
            self.overlays.reset_settings_scroll();
        }
    }

    pub(super) fn reload_plugins(&mut self, cx: &mut Context<Self>) {
        let (enabled_ids, out) = self.app.reload_plugins(Instant::now());
        self.apply_plugin_outcome(out, None, cx);
        self.prune_removed_plugin_ui_state(&enabled_ids);
        self.reconcile_plugin_presets(None, cx);
        self.reconcile_custom_workbench_ui(None, cx);
        self.clear_missing_plugin_detail();
        let wid = self.window_id;
        cx.defer(move |cx| {
            WindowManager::broadcast_plugin_lifecycle(
                wid,
                PluginLifecycleBroadcast::Reloaded(enabled_ids),
                cx,
            );
        });
        self.sync_viewport_effects(cx);
        self.notify_ui(cx);
    }

    /// Cleans up window-local plugin UI state (active slider drag, sidebar form buffers,
    /// plugin detail page, per-window SVG cache, and theme/preset fallbacks) when a sibling
    /// window disables, uninstalls, reloads, or resets plugins.
    pub(super) fn on_peer_plugin_lifecycle(
        &mut self,
        event: &PluginLifecycleBroadcast,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.poll_plugins(window, cx);
        match event {
            PluginLifecycleBroadcast::Disabled(pid) => {
                self.clear_plugin_sidebar_runtime(pid);
                self.clear_plugin_workbench_pending(pid);
            }
            PluginLifecycleBroadcast::Uninstalled(pid) => {
                if !self.app.plugins().list().iter().any(|p| p.id == *pid) {
                    self.clear_plugin_sidebar_runtime(pid);
                    self.clear_plugin_workbench_pending(pid);
                }
            }
            PluginLifecycleBroadcast::Reloaded(enabled_ids) => {
                self.prune_removed_plugin_ui_state(enabled_ids);
            }
            PluginLifecycleBroadcast::ResetAppearance(cleared_ids) => {
                for pid in cleared_ids {
                    self.clear_plugin_sidebar_runtime(pid);
                    self.clear_plugin_workbench_pending(pid);
                }
                self.clear_plugin_slider_drag();
            }
        }
        self.clear_missing_plugin_detail();
        self.reconcile_plugin_presets(Some(window), cx);
        self.reconcile_custom_workbench_ui(Some(window), cx);
        self.sync_theme_tokens(cx);
        self.sync_viewport_effects(cx);
        self.notify_ui(cx);
    }

    pub(super) fn trigger_github_plugin_update_check(
        &mut self,
        only_plugin: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        let wid = self.window_id;
        WindowManager::set_plugin_updater_target(wid, cx);
        let (started, count) =
            self.app
                .plugins_mut()
                .check_github_updates(true, only_plugin, Instant::now());
        if started {
            cx.defer(move |cx| WindowManager::broadcast_github_mirror(wid, cx));
            if only_plugin.is_some() {
                self.show_toast(
                    loc.pick("正在检查插件更新…", "Checking plugin updates…"),
                    cx,
                );
            } else {
                self.show_toast(
                    loc.pick(
                        "正在后台检查全部 GitHub 插件更新…",
                        "Checking updates for all GitHub plugins…",
                    ),
                    cx,
                );
            }
            self.notify_ui(cx);
        } else if count == 0 {
            self.show_toast(
                loc.pick(
                    "当前没有可检查更新的未锁定 GitHub 插件",
                    "No unpinned GitHub plugins eligible for update checks",
                ),
                cx,
            );
        } else {
            self.show_toast(
                loc.pick(
                    "插件更新检查正在进行中，请稍候…",
                    "Plugin update check already in progress…",
                ),
                cx,
            );
        }
    }

    pub(super) fn set_plugin_github_policy(
        &mut self,
        plugin_id: &str,
        auto_update: bool,
        unpin: bool,
        cx: &mut Context<Self>,
    ) {
        let out = self
            .app
            .set_plugin_github_policy(plugin_id, auto_update, unpin);
        self.apply_plugin_outcome(out, None, cx);
        self.notify_ui(cx);
        if unpin {
            let loc = self.ui_locale();
            self.show_toast(
                loc.pick(
                    "已解除版本锁定并开启自动更新",
                    "Version unpinned and auto-update enabled",
                ),
                cx,
            );
        }
    }

    pub(super) fn open_plugin_github_review(
        &mut self,
        plugin_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let wid = self.window_id;
        let out = self.app.open_plugin_github_review(plugin_id);
        self.apply_plugin_outcome(out, Some(window), cx);
        cx.defer(move |cx| WindowManager::broadcast_github_mirror(wid, cx));
        self.notify_ui(cx);
    }
}

fn arm_overlay_wake<T>(slot: &mut Option<T>, make_task: impl FnOnce() -> T) {
    // Unconditionally replace any armed wake task so shorter retry timers cancel longer cues.
    *slot = Some(make_task());
}

fn is_plugin_info_live(info: &iris_plugin_host::PluginInfo) -> bool {
    info.enabled
        && !info.runtime_auto_paused
        && matches!(
            info.status,
            iris_plugin_host::PluginStatus::Dormant
                | iris_plugin_host::PluginStatus::Loading
                | iris_plugin_host::PluginStatus::Ready
        )
}

#[cfg(test)]
mod tests {
    use super::super::workbench_view::TrustedModalStack;
    use super::{
        TrustedModal, TrustedModalKind, arm_overlay_wake, is_plugin_info_live,
        should_clear_slider_drag,
    };

    #[test]
    fn slider_drag_clearing_matches_modal_identity_and_sidebar_visibility() {
        let sb_drag = Some(("iris.guides", None));
        let md_drag = Some(("iris.guides", Some("auth")));

        // Sidebar drag survives when no modal is open, sidebar is visible, and panel remains present.
        assert!(!should_clear_slider_drag(
            sb_drag,
            false,
            false,
            None,
            true,
            |pid| pid == "iris.guides"
        ));
        // Sidebar drag clears on overlay close, modal open, trusted modal, sidebar hide, or panel removal.
        assert!(should_clear_slider_drag(
            sb_drag,
            true,
            false,
            None,
            true,
            |_| true
        ));
        assert!(should_clear_slider_drag(
            sb_drag,
            false,
            true,
            None,
            true,
            |_| true
        ));
        assert!(should_clear_slider_drag(
            sb_drag,
            false,
            false,
            Some(("iris.guides", "auth")),
            true,
            |_| true
        ));
        assert!(should_clear_slider_drag(
            sb_drag,
            false,
            false,
            None,
            false,
            |_| true
        ));
        assert!(should_clear_slider_drag(
            sb_drag,
            false,
            false,
            None,
            true,
            |pid| pid == "other.plugin"
        ));

        // Modal drag stays alive ONLY while the exact `(plugin_id, modal_id)` stays active.
        assert!(!should_clear_slider_drag(
            md_drag,
            false,
            false,
            Some(("iris.guides", "auth")),
            false,
            |_| false
        ));
        // Replacing modal with another modal (same plugin or different plugin) clears the drag!
        assert!(should_clear_slider_drag(
            md_drag,
            false,
            false,
            Some(("iris.guides", "settings")),
            true,
            |_| true
        ));
        assert!(should_clear_slider_drag(
            md_drag,
            false,
            false,
            Some(("other.plugin", "auth")),
            true,
            |_| true
        ));
        assert!(should_clear_slider_drag(
            md_drag,
            false,
            false,
            None,
            true,
            |_| true
        ));
        assert!(should_clear_slider_drag(
            md_drag,
            false,
            true,
            Some(("iris.guides", "auth")),
            true,
            |_| true
        ));
        assert!(should_clear_slider_drag(
            md_drag,
            true,
            false,
            Some(("iris.guides", "auth")),
            true,
            |_| true
        ));
    }

    #[test]
    fn reconcile_pending_workbench_modals_clears_all_four_stale_modals_on_disable_and_reload() {
        use iris_core::ownership::{AutomationOwner, ControlledStateKey};

        let make_consent = |pid: &str| iris_app::WorkbenchConsentPrompt {
            plugin_id: pid.to_owned(),
            plugin_name: pid.to_owned(),
            installation_id: format!("inst-{pid}"),
            content_digest: [3; 32],
            has_wasm_code: true,
            permissions: Default::default(),
            derived_scope: Default::default(),
            title: "Consent".into(),
            summary: String::new(),
            capabilities_lines: Vec::new(),
            boundary_guarantees: Vec::new(),
        };

        let mut stack = TrustedModalStack::default();
        stack.push(TrustedModal::WorkbenchConsent(Box::new(make_consent(
            "plugin.a",
        ))));
        stack.push(TrustedModal::sample_preset_guard(&["plugin.b", "plugin.c"]));
        stack.push(TrustedModal::SubtitleTransfer(
            super::super::workbench_view::SubtitleTransferPromptState::test_for_plugin("plugin.d"),
        ));
        stack.push(TrustedModal::AutomationConflict {
            request: 1,
            key: ControlledStateKey::PlaybackSpeed,
            active_owner: AutomationOwner::new("plugin.a", "rule.1"),
            challenger: AutomationOwner::new("plugin.b", "rule.2"),
        });

        // Disabling an unrelated plugin leaves all 4 pending modals intact.
        stack.prune_for_plugin(|pid| pid != "plugin.other");
        assert!(stack.has(TrustedModalKind::WorkbenchConsent));
        assert!(stack.has(TrustedModalKind::PresetStreamGuard));
        assert!(stack.has(TrustedModalKind::SubtitleTransfer));
        assert!(stack.has(TrustedModalKind::AutomationConflict));

        // Disabling plugin.b clears both PresetStreamGuard and AutomationConflict
        // (matching challenger), while keeping unrelated consent and subtitle transfer.
        stack.prune_for_plugin(|pid| pid != "plugin.b");
        assert!(stack.has(TrustedModalKind::WorkbenchConsent));
        assert!(!stack.has(TrustedModalKind::PresetStreamGuard));
        assert!(stack.has(TrustedModalKind::SubtitleTransfer));
        assert!(!stack.has(TrustedModalKind::AutomationConflict));

        // Reload leaving only plugin.c enabled clears consent (plugin.a), subtitle transfer
        // (plugin.d), and any conflict where active_owner is disabled.
        stack.push(TrustedModal::AutomationConflict {
            request: 1,
            key: ControlledStateKey::PlaybackSpeed,
            active_owner: AutomationOwner::new("plugin.a", "rule.1"),
            challenger: AutomationOwner::new("plugin.c", "rule.2"),
        });
        stack.prune_for_plugin(|pid| pid == "plugin.c");
        assert!(stack.is_empty());
    }

    #[test]
    fn is_plugin_info_live_rejects_disabled_paused_stopping_and_faulted_plugins() {
        use iris_api::v2::ErrorCode;
        use iris_plugin_host::{PluginInfo, PluginStatus, RuntimeState};

        let make_info = |enabled: bool, auto_paused: bool, status: PluginStatus| PluginInfo {
            id: "plugin.auto".into(),
            enabled,
            status,
            runtime_state: RuntimeState::Dormant,
            runtime_auto_paused: auto_paused,
            installed: None,
            manifest: None,
            workbench: None,
            binding: None,
            sources: None,
            source_summaries: Default::default(),
        };

        assert!(is_plugin_info_live(&make_info(
            true,
            false,
            PluginStatus::Ready
        )));
        assert!(is_plugin_info_live(&make_info(
            true,
            false,
            PluginStatus::Dormant
        )));
        assert!(is_plugin_info_live(&make_info(
            true,
            false,
            PluginStatus::Loading
        )));
        assert!(!is_plugin_info_live(&make_info(
            false,
            false,
            PluginStatus::Ready
        )));
        assert!(!is_plugin_info_live(&make_info(
            true,
            true,
            PluginStatus::Ready
        )));
        assert!(!is_plugin_info_live(&make_info(
            true,
            false,
            PluginStatus::Disabled
        )));
        assert!(!is_plugin_info_live(&make_info(
            true,
            false,
            PluginStatus::Stopping
        )));
        assert!(!is_plugin_info_live(&make_info(
            true,
            false,
            PluginStatus::FaultSuspended
        )));
        assert!(!is_plugin_info_live(&make_info(
            true,
            false,
            PluginStatus::Failed(ErrorCode::Internal)
        )));
    }

    #[test]
    fn arm_overlay_wake_unconditionally_replaces_and_drops_previous_timer() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let long_dropped = Arc::new(AtomicBool::new(false));
        let short_dropped = Arc::new(AtomicBool::new(false));
        let mut slot: Option<DropFlag> = None;

        arm_overlay_wake(&mut slot, || DropFlag(Arc::clone(&long_dropped)));
        assert!(!long_dropped.load(Ordering::SeqCst));

        // Scheduling a shorter retry wake while a long wake is armed must cancel/drop the long one.
        arm_overlay_wake(&mut slot, || DropFlag(Arc::clone(&short_dropped)));
        assert!(long_dropped.load(Ordering::SeqCst));
        assert!(!short_dropped.load(Ordering::SeqCst));
    }
}
