//! Keyboard focus lent to blocking overlays. OverlayState remains the sole source
//! of which surface is open and which one Esc dismisses.

use crate::ui::strings::feedback;
use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, Context, Div, Entity, EntityInputHandler, FocusHandle,
    InteractiveElement, KeyContext, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    Pixels, Point, Stateful, UTF16Selection, Window,
};
use iris_api::content::SubmitKeys;
use iris_core::catalog::SidebarMode;

use super::WindowShell;
use super::actions::{FindMarkdown, OsCopy, OsCut, OsPaste, OsSelectAll, SaveMarkdown};
use super::kit::text_buffer::{TextInputBuffers, TextInputState};
use super::kit::text_field::{ActiveSlot, TextFieldDrag, TextFieldKind, TextFieldMouseDown};
pub(super) use super::state::FocusTarget;
use super::state::{BrowsePage, FormKeyScope, classify_form_key, dialog_keys, settings_keys};
use super::views::model_listener;
use crate::platform::IS_MACOS;
use crate::theme::ThemeTokens;

impl WindowShell {
    // Called before assigning a new dialog's field key. Ordinary menus do not
    // assign a field, so reconcile_input_focus can do this at their open sites.
    pub(super) fn begin_overlay_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.app
            .playback_mut()
            .cancel_temporary_speed_boost(iris_app::SpeedBoostCancelReason::SuppressUntilRelease);
        let settings = self.is_settings_window(window);
        let for_prompt = !settings && self.prompt_covers_forms();
        let form_focused = self.text_inputs.form_focused_here(window);
        if form_focused {
            self.finish_document_composition(cx);
        }
        let ti = &mut self.text_inputs;
        self.overlays.focus_for(settings).capture(
            &mut ti.buffers,
            ti.search_focus.is_focused(window),
            ti.palette_focus.is_focused(window),
            form_focused,
            for_prompt,
        );
        if ti.form_belongs_here(window) {
            ti.reset_text_interaction();
        }
        ti.overlay_focus.focus(window, cx);
    }

    pub(super) fn search_visible(&self) -> bool {
        self.text_inputs.search_open
            && self.app.active_custom_workbench().is_none()
            && self.native_panel_visible(SidebarMode::Browse)
            && self.effective_browse_page() == BrowsePage::Location
            && !self.has_blocking_overlay()
    }

    pub(super) fn focus_directory_search(&mut self, window: &mut Window, cx: &mut App) {
        self.catalog_ui.sidebar_kb_active = false;
        self.catalog_ui.dir_focus = None;
        self.text_inputs.search_focus.focus(window, cx);
    }

    pub(super) fn leave_directory_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.text_inputs.search_focus.is_focused(window) {
            self.catalog_ui.dir_focus = None;
            self.text_inputs.reset_text_interaction();
            self.focus_surface(window, cx);
            self.notify_ui(cx);
        }
    }

    pub(super) fn focus_surface(&self, window: &mut Window, cx: &mut App) {
        if self.is_settings_window(window) || self.has_blocking_overlay() {
            self.text_inputs.overlay_focus.focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
    }

    pub(in crate::ui) fn reconcile_input_focus(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.is_settings_window(window);
        let blocking = if settings {
            self.overlays.settings_open
        } else {
            self.has_blocking_overlay()
        };
        if blocking {
            self.cancel_edge_hover_dwell();
        }
        let prompt = !settings && self.prompt_covers_forms();
        if self.overlays.focus_for(settings).needs_capture(
            blocking,
            prompt,
            self.text_inputs.overlay_focus.is_focused(window),
        ) {
            self.begin_overlay_focus(window, cx);
        }
        self.overlays
            .sync_closed_overlay_inputs(&mut self.text_inputs.buffers);
        let ti = &self.text_inputs;
        let form_focused_any = ti.form_focus.is_focused(window);
        let form_belongs = ti.form_belongs_here(window);
        let form_focused = form_belongs && form_focused_any;
        let foreign_form_focused = form_focused_any && !form_belongs;
        let form_visible = form_focused
            && ti.active_form_key().is_some_and(|key| {
                ti.form_fields.contains_key(key) && self.is_form_key_visible(key)
            });
        let recorder_focused = ti.recorder_focus.is_focused(window);
        let recording = !prompt && self.overlays.is_recording(recorder_focused);
        let palette_visible = self.overlays.palette_open && !prompt;
        let palette_invalid = ti.palette_focus.is_focused(window) && !palette_visible;
        let invalid = (ti.search_focus.is_focused(window) && !self.search_visible())
            || palette_invalid
            || (form_focused && !form_visible)
            || (recorder_focused && !recording);
        // The closing surface clears only its own field key. A different
        // field can already be using the very same form_focus handle.
        let owns_handle = ti.overlay_focus.is_focused(window)
            || palette_invalid
            || form_focused
            || (recorder_focused && !recording);
        let covering_settings = self.overlays.dialog.is_some() || recording;
        let focused_field = if form_focused {
            ti.active_form_key()
        } else {
            None
        };
        let target = self.overlays.focus_for(settings).release(
            blocking,
            prompt,
            covering_settings,
            owns_handle,
            focused_field,
        );
        let mut dirty = !form_visible && self.clear_form_key_here(window, cx);
        if settings && !recording && self.overlays.recording_shortcut.take().is_some() {
            self.overlays.shortcut_conflict = None;
            dirty = true;
        }
        if invalid || target.is_some() {
            if form_belongs {
                self.text_inputs.reset_text_interaction();
            }
            match target.map(|target| {
                target.validated(
                    &self.text_inputs,
                    self.search_visible(),
                    palette_visible,
                    |key| self.is_form_key_visible(key),
                )
            }) {
                Some(FocusTarget::Search) => self.text_inputs.search_focus.focus(window, cx),
                Some(FocusTarget::Palette) => self.text_inputs.palette_focus.focus(window, cx),
                Some(FocusTarget::Form(key)) => {
                    self.text_inputs.focus_form(key, window, cx);
                    self.document_edited(cx);
                }
                _ => self.focus_surface(window, cx),
            }
            dirty = true;
        } else if foreign_form_focused {
            // Another native window (e.g. a detached panel or settings window) owns
            // `form_focus`. Return this window's own GPUI focus to its root surface
            // without disturbing the active field owned by that other window.
            self.focus_surface(window, cx);
            dirty = true;
        }
        if !settings {
            self.sync_secondary_subtitle_titlebar_clearance(cx);
        }
        if dirty {
            self.notify_ui(cx);
        }
    }

    pub(in crate::ui) fn text_field_min_height(
        &self,
        kind: &TextFieldKind,
        t: ThemeTokens,
    ) -> Pixels {
        match kind {
            TextFieldKind::Search | TextFieldKind::Palette => t.control_h_sm,
            TextFieldKind::Form { key, .. } if settings_keys::is_transient(key) => t.control_h_sm,
            TextFieldKind::Form { .. } => t.control_h_md,
        }
    }

    pub(in crate::ui) fn is_catalog_field(kind: &TextFieldKind) -> bool {
        matches!(kind, TextFieldKind::Form { key, .. } if matches!(
            classify_form_key(key), FormKeyScope::PlaylistEpisode | FormKeyScope::Catalog { .. }
        ))
    }

    pub(in crate::ui) fn focus_catalog_field(
        &mut self,
        kind: &TextFieldKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let TextFieldKind::Form {
            key, seed, secret, ..
        } = kind
            && self.claim_text_input(kind, cx)
        {
            self.focus_form_field(key.clone(), seed.as_deref(), *secret, window, cx);
            self.notify_ui(cx);
        }
    }

    pub(in crate::ui) fn text_field_supports_clear(&self, kind: &TextFieldKind) -> bool {
        match kind {
            TextFieldKind::Palette | TextFieldKind::Search => true,
            TextFieldKind::Form { key, .. } => matches!(
                key.as_str(),
                settings_keys::GLOBAL_SEARCH | settings_keys::PLUGIN_DIR_SEARCH | dialog_keys::URL
            ),
        }
    }

    pub(in crate::ui) fn text_field_can_dismiss_menu(&self) -> bool {
        self.overlays.has_menu_or_modal() && !self.has_active_modal()
    }

    // Input can be hit via the previous frame while an anchored menu is
    // changing. A deliberate field selection supersedes its saved focus.
    fn claim_text_input(&mut self, kind: &TextFieldKind, cx: &mut Context<Self>) -> bool {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        if let Some(preview) = self.control_preview.as_mut() {
            return matches!(kind, TextFieldKind::Form { key, .. } if preview.claim_field(key));
        }
        if self.text_field_can_dismiss_menu() {
            self.overlays.close_menus();
            self.wake_cursor(cx);
            self.notify_ui(cx);
        }
        match kind {
            TextFieldKind::Form { key, .. } => self.is_form_key_visible(key),
            TextFieldKind::Search => self.search_visible(),
            TextFieldKind::Palette => self.overlays.palette_open && !self.has_trusted_modal(),
        }
    }

    pub(in crate::ui) fn is_form_key_visible(&self, key: &str) -> bool {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        if let Some(preview) = &self.control_preview {
            return preview.field_visible(key);
        }
        let modal_visible = self.has_trusted_modal() || self.has_floating_plugin_modal();
        if key.starts_with("doc:") || key.starts_with("dock:") {
            return self.panel_key_visible(key);
        }
        match classify_form_key(key) {
            FormKeyScope::PluginModal(_) => {
                let blocked_by_overlay =
                    self.is_active_plugin_modal_inline() && self.overlays.has_menu_or_modal();
                !self.has_trusted_modal()
                    && !blocked_by_overlay
                    && self.plugins().window().active_modal_session().is_some_and(
                        |(pid, modal, session)| {
                            self.text_inputs.is_current_modal(session)
                                && self
                                    .text_inputs
                                    .modal_has_visible_input_key(pid, modal, key)
                        },
                    )
            }
            FormKeyScope::SidebarPlugin {
                plugin_id,
                input_id,
            } => {
                if self.visible_plugin_panel().as_deref() != Some(plugin_id)
                    && !self.workbench_content_visible(plugin_id)
                {
                    return false;
                }
                !modal_visible
                    && !self.overlays.has_menu_or_modal()
                    && self
                        .visible_sidebar_panels()
                        .find(|(pid, _, _)| *pid == plugin_id)
                        .is_some_and(|(pid, panel, _)| {
                            panel.sections.iter().enumerate().any(|(si, section)| {
                                self.plugin_section_toggle(pid, si, section)
                                    .is_none_or(|(_, collapsed)| !collapsed)
                                    && TextInputBuffers::has_input(&section.widgets, input_id)
                            })
                        })
            }
            FormKeyScope::Settings(_) => {
                self.overlays.settings_open
                    && !modal_visible
                    && self.overlays.dialog.is_none()
                    && self.overlays.is_settings_form_key_visible(
                        key,
                        !self
                            .form_value(settings_keys::GLOBAL_SEARCH)
                            .trim()
                            .is_empty(),
                    )
            }
            FormKeyScope::BuiltinDialog(_) => {
                !modal_visible
                    && self
                        .overlays
                        .dialog
                        .as_ref()
                        .is_some_and(|dialog| dialog.has_input(key))
            }
            FormKeyScope::DocumentPage => {
                !self.has_blocking_overlay() && self.document_viewer.page_field_visible()
            }
            FormKeyScope::PlaylistEpisode => {
                !self.has_blocking_overlay()
                    && self.native_panel_visible(SidebarMode::Playlist)
                    && self.catalog_ui.playlist_segment_menu.is_some()
                    && self.app.playlist_view().episode_segments().len() > 1
            }
            FormKeyScope::Catalog { instance, visit } => {
                !self.has_blocking_overlay()
                    && self
                        .app
                        .active_custom_workbench()
                        .is_some_and(|wb| wb.workbench_instance_id.0 == instance)
                    && self.plugins().live_catalog_visit(visit).is_some()
            }
            FormKeyScope::Other(_) => false,
        }
    }

    fn owns_text_drag(&self, window: &Window) -> bool {
        self.text_inputs.active_drag.as_ref().is_some_and(|drag| {
            active_slot(self, window) == Some(drag.slot)
                && (drag.slot != ActiveSlot::Form
                    || drag.form_key.as_deref() == self.text_inputs.active_form_key())
        })
    }

    pub(in crate::ui) fn handle_text_field_drag_move(
        &mut self,
        ev: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.owns_text_drag(window) {
            return false;
        }
        if let Some(mut drag) = self
            .text_inputs
            .active_drag
            .as_ref()
            .and_then(|d| d.picture)
        {
            if ev.pressed_button != Some(MouseButton::Left) {
                self.text_inputs.clear_drag();
                self.notify_ui(cx);
                return false;
            }
            if slot_mut(self, ActiveSlot::Form).is_some_and(|s| drag.update(s, ev.position)) {
                self.text_inputs.active_drag.as_mut().unwrap().picture = Some(drag);
            } else {
                self.text_inputs.clear_drag();
            }
            self.notify_ui(cx);
            return true;
        }
        let Some((slot_id, form_key, fallback_painted)) = self
            .text_inputs
            .active_drag
            .as_ref()
            .map(|drag| (drag.slot, drag.form_key.clone(), drag.painted.clone()))
        else {
            return false;
        };
        if ev.pressed_button != Some(MouseButton::Left) {
            self.text_inputs.active_drag = None;
            return false;
        }
        // Prefer the freshest painted layout (updated when horizontal scroll shifts
        // during drag), falling back to the layout captured on mouse-down.
        let drag_painted = self
            .text_inputs
            .active_layout
            .borrow()
            .as_ref()
            .filter(|layout| layout.matches(slot_id, form_key.as_deref()))
            .map_or(fallback_painted, |layout| layout.painted.clone());
        let (display_idx, upstream) = drag_painted.hit(ev.position);
        if let Some(state) = slot_mut(self, slot_id) {
            let prev_sel = state.selected_range.clone();
            let prev_rev = state.selection_reversed;
            state.set_cursor_from_display(display_idx, drag_painted.projection(state), true);
            if let Some(draft) = &mut state.draft {
                draft.upstream = upstream;
            }
            let sel_changed =
                state.selected_range != prev_sel || state.selection_reversed != prev_rev;
            let outside_x = ev.position.x < drag_painted.bounds.origin.x
                || ev.position.x > drag_painted.bounds.origin.x + drag_painted.bounds.size.width;
            let state_is_multiline = state.draft.is_some();
            if sel_changed {
                window.notify_text_selection_changed(slot_focus_handle(self, slot_id));
            }
            if sel_changed || outside_x || state_is_multiline {
                self.notify_ui(cx);
            }
        }
        true
    }

    pub(in crate::ui) fn handle_text_field_drag_up(
        &mut self,
        pos: Point<Pixels>,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.owns_text_drag(w) {
            return false;
        }
        let Some(active) = self.text_inputs.active_drag.take() else {
            return false;
        };
        if let Some(drag) = active.picture {
            if slot_mut(self, ActiveSlot::Form).is_some_and(|field| drag.finish(field, pos)) {
                w.notify_text_input_changed(&self.text_inputs.form_focus);
                on_slot_edited(self, ActiveSlot::Form, cx);
            } else {
                self.notify_ui(cx);
            }
        }
        true
    }

    pub(in crate::ui) fn handle_text_field_clear_click(
        &mut self,
        kind: &TextFieldKind,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.claim_text_input(kind, cx) {
            return;
        }
        self.text_inputs.active_drag = None;
        match kind {
            TextFieldKind::Search => {
                self.text_inputs.search_input.clear();
                self.focus_directory_search(w, cx);
                w.notify_text_input_changed(&self.text_inputs.search_focus);
                self.clear_directory_search(cx);
            }
            TextFieldKind::Palette => {
                self.text_inputs.palette_input.clear();
                self.text_inputs.palette_focus.focus(w, cx);
                w.notify_text_input_changed(&self.text_inputs.palette_focus);
                on_slot_edited(self, ActiveSlot::Palette, cx);
            }
            TextFieldKind::Form {
                key, seed, secret, ..
            } => {
                self.focus_form_field(key.clone(), seed.as_deref(), *secret, w, cx);
                if let Some(state) = self.text_inputs.form_fields.get_mut(key) {
                    state.clear();
                }
                w.notify_text_input_changed(&self.text_inputs.form_focus);
                on_slot_edited(self, ActiveSlot::Form, cx);
            }
        }
    }

    pub(in crate::ui) fn handle_text_field_mouse_down(
        &mut self,
        click: TextFieldMouseDown<'_>,
        ev: &MouseDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.claim_text_input(click.kind, cx) {
            return;
        }
        let slot = match click.kind {
            TextFieldKind::Search => {
                self.focus_directory_search(w, cx);
                ActiveSlot::Search
            }
            TextFieldKind::Palette => {
                self.text_inputs.palette_focus.focus(w, cx);
                ActiveSlot::Palette
            }
            TextFieldKind::Form {
                key, seed, secret, ..
            } => {
                if let Some(area) = click.area {
                    if let Some((pid, owner)) = &area.owner {
                        if owner.is_empty()
                            || self.plugins().window().content_owner(pid).as_deref()
                                != Some(owner.as_str())
                        {
                            return;
                        }
                        self.text_inputs.bind_text_area_owner(pid, owner);
                    }
                    if !self
                        .text_inputs
                        .ensure_text_area(key, seed.as_deref().unwrap_or(""))
                    {
                        self.show_toast(feedback::too_many_drafts(self.ui_locale()), cx);
                        return;
                    }
                }
                self.focus_form_field(key.clone(), seed.as_deref(), *secret, w, cx);
                ActiveSlot::Form
            }
        };
        let composing = slot_ref(self, slot).is_some_and(|state| state.marked_range.is_some());
        if let Some(state) = slot_mut(self, slot) {
            let view = click.layout.and_then(|p| p.projection(state));
            if let Some(painted) = click.layout
                && view.is_some()
                && !ev.modifiers.shift
                && !composing
                && let Some(drag) = super::kit::text_field::PictureDrag::start(state, ev.position)
            {
                self.text_inputs.active_drag = Some(TextFieldDrag {
                    picture: Some(drag),
                    slot,
                    form_key: click.drag_target.1.clone(),
                    painted: painted.clone(),
                });
                self.notify_ui(cx);
                return;
            }
            if !ev.modifiers.shift
                && !composing
                && view.is_some()
                && let Some(offset) = click.layout.and_then(|p| p.frame_at(ev.position))
            {
                state.select_word_at_display(offset, view);
                self.text_inputs.active_drag = None;
            } else if ev.click_count >= 3 {
                state.select_all();
                self.text_inputs.active_drag = None;
            } else if ev.click_count == 2 {
                if let Some(painted) = click.layout {
                    let (display_idx, _) = painted.hit(ev.position);
                    state.select_word_at_display(display_idx, view);
                } else {
                    state.select_all();
                }
                self.text_inputs.active_drag = None;
            } else if let Some(painted) = click.layout {
                let (display_idx, upstream) = painted.hit(ev.position);
                if !ev.modifiers.shift && !composing {
                    if painted.toggle_task(state, display_idx) {
                        w.notify_text_input_changed(slot_focus_handle(self, slot));
                        on_slot_edited(self, slot, cx);
                        return;
                    }
                    if state.area.as_ref().is_some_and(|a| a.time_links)
                        && let Some(token) = view.and_then(|v| v.token_at(display_idx))
                        && let Some((ms, media)) = state.inline_timestamp(token)
                    {
                        if !state.selected_range.is_empty() {
                            state.move_right(false);
                            w.notify_text_selection_changed(slot_focus_handle(self, slot));
                            self.notify_ui(cx);
                        }
                        self.seek_active_document(ms, media.as_deref(), cx);
                        return;
                    }
                }
                state.set_cursor_from_display(display_idx, view, ev.modifiers.shift);
                if let Some(draft) = &mut state.draft {
                    draft.upstream = upstream;
                }
                self.text_inputs.active_drag = Some(TextFieldDrag {
                    picture: None,
                    slot: click.drag_target.0,
                    form_key: click.drag_target.1.clone(),
                    painted: painted.clone(),
                });
            } else {
                self.text_inputs.active_drag = None;
            }
        }
        if slot == ActiveSlot::Form
            && composing
            && slot_ref(self, slot).is_some_and(|s| s.marked_range.is_none())
        {
            self.document_edited(cx);
        }
        w.notify_text_selection_changed(slot_focus_handle(self, slot));
        if click.dismiss_menu {
            self.reconcile_input_focus(w, cx);
            self.reconcile_dock_hover(w, cx);
        }
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn attach_focused_text_field_handlers(
        el: Stateful<Div>,
        model: &Entity<Self>,
        focus_handle: &FocusHandle,
        ctx_tag: &'static str,
        slot_id: ActiveSlot,
        kind_key: TextFieldKind,
        submit_keys: Option<SubmitKeys>,
    ) -> Stateful<Div> {
        let mut kc = KeyContext::default();
        kc.add(ctx_tag);
        kc.add("TextInput");
        let save = kind_key.clone();
        let weak_key = model.downgrade();
        el.track_focus(focus_handle)
            .key_context(kc)
            .on_action(model_listener(
                model,
                move |shell, _: &FindMarkdown, w, cx| {
                    if active_slot(shell, w) == Some(slot_id)
                        && let Some(key) = shell.text_inputs.active_form_key().map(str::to_owned)
                    {
                        shell.open_note_find(&key, w, cx);
                    }
                    cx.stop_propagation();
                },
            ))
            .on_action(model_listener(
                model,
                move |shell, _: &SaveMarkdown, w, cx| {
                    if active_slot(shell, w) == Some(slot_id)
                        && slot_ref(shell, slot_id)
                            .is_some_and(|i| i.is_markdown() && i.marked_range.is_none())
                        && let TextFieldKind::Form {
                            key,
                            on_enter: Some(cb),
                            ..
                        } = &save
                        && shell.text_inputs.active_form_key() == Some(key.as_str())
                    {
                        cb(shell, w, cx);
                    }
                    cx.stop_propagation();
                },
            ))
            .on_action(model_listener(model, move |this, _: &OsCut, w, cx| {
                if active_slot(this, w) == Some(slot_id) {
                    exec_cut(this, slot_id, w, cx);
                }
                cx.stop_propagation();
            }))
            .on_action(model_listener(model, move |this, _: &OsCopy, w, cx| {
                if active_slot(this, w) == Some(slot_id) {
                    exec_copy(this, slot_id, cx);
                }
                cx.stop_propagation();
            }))
            .on_action(model_listener(model, move |this, _: &OsPaste, w, cx| {
                if active_slot(this, w) == Some(slot_id) {
                    exec_paste(this, slot_id, w, cx);
                }
                cx.stop_propagation();
            }))
            .on_action(model_listener(
                model,
                move |this, _: &OsSelectAll, w, cx| {
                    if active_slot(this, w) == Some(slot_id) {
                        exec_select_all(this, slot_id, w, cx);
                    }
                    cx.stop_propagation();
                },
            ))
            .on_key_down(move |ev: &KeyDownEvent, w, cx| {
                let _ = weak_key.update(cx, |this, cx| {
                    handle_text_field_key(this, &kind_key, submit_keys, ev, w, cx);
                });
            })
    }
}

fn active_slot(shell: &WindowShell, window: &Window) -> Option<ActiveSlot> {
    let ti = &shell.text_inputs;
    if shell.has_document_confirmation() && !shell.is_settings_window(window) {
        return None;
    }
    if shell.overlays.palette_open && ti.palette_focus.is_focused(window) {
        Some(ActiveSlot::Palette)
    } else if ti.search_open && ti.search_focus.is_focused(window) {
        Some(ActiveSlot::Search)
    } else if ti.form_focused_here(window)
        && ti
            .active_form_key()
            .is_some_and(|key| ti.form_fields.contains_key(key) && shell.is_form_key_visible(key))
    {
        Some(ActiveSlot::Form)
    } else {
        None
    }
}

fn slot_ref(shell: &WindowShell, slot: ActiveSlot) -> Option<&TextInputState> {
    let ti = &shell.text_inputs;
    match slot {
        ActiveSlot::Search => Some(&ti.search_input),
        ActiveSlot::Palette => Some(&ti.palette_input),
        ActiveSlot::Form => ti.form_fields.get(ti.active_form_key()?),
    }
}

fn slot_mut(shell: &mut WindowShell, slot: ActiveSlot) -> Option<&mut TextInputState> {
    let buffers = &mut shell.text_inputs.buffers;
    match slot {
        ActiveSlot::Search => Some(&mut buffers.search_input),
        ActiveSlot::Palette => Some(&mut buffers.palette_input),
        ActiveSlot::Form => buffers.active_form_mut(),
    }
}

fn slot_focus_handle(shell: &WindowShell, slot: ActiveSlot) -> &FocusHandle {
    match slot {
        ActiveSlot::Search => &shell.text_inputs.search_focus,
        ActiveSlot::Palette => &shell.text_inputs.palette_focus,
        ActiveSlot::Form => &shell.text_inputs.form_focus,
    }
}

impl WindowShell {
    // A shared form focus handle can switch editors without a native
    // unmark event. Deliver the completed edit before changing its owner.
    fn finish_document_composition(&mut self, cx: &mut Context<Self>) {
        if self.text_inputs.finish_document_composition() {
            self.document_edited(cx);
        }
    }

    pub(in crate::ui) fn clear_form_key_here(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.text_inputs.form_belongs_here(window) {
            return false;
        }
        // The autosave policy needs the original key, even if the pointer
        // press moved native focus before the IME sent its unmark event.
        self.finish_document_composition(cx);
        self.text_inputs.clear_active_form()
    }

    pub(super) fn focus_form_field(
        &mut self,
        key: String,
        seed: Option<&str>,
        secret: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.text_inputs.active_form_key() != Some(key.as_str())
            || !self.text_inputs.form_belongs_here(window)
        {
            self.finish_document_composition(cx);
        }
        self.overlays.recording_shortcut = None;
        self.overlays.shortcut_conflict = None;
        // A timed turn would replace the in-progress page number.
        if key == super::state::DOCUMENT_PAGE_FIELD {
            self.document_viewer.pause();
            self.catalog_ui.sidebar_kb_active = false;
        }
        let ti = &mut self.text_inputs;
        let state = ti
            .form_fields
            .entry(key.clone())
            .or_insert_with(|| TextInputState::with_text(seed.unwrap_or("")));
        if secret {
            state.mark_secret();
        }

        ti.focus_form(key, window, cx);
    }
}
fn on_slot_edited(shell: &mut WindowShell, slot: ActiveSlot, cx: &mut Context<WindowShell>) {
    #[cfg(any(debug_assertions, feature = "devtools"))]
    if let Some(preview) = shell.control_preview.as_mut() {
        preview.record("field");
        shell.notify_ui(cx);
        return;
    }
    match slot {
        ActiveSlot::Search => {
            shell.catalog_ui.dir_focus = None;
            shell.filter_directory_rows(cx);
        }
        ActiveSlot::Palette => {
            shell.overlays.palette_selection.take();
            shell.overlays.palette_scroll.scroll_to(Default::default());
        }
        ActiveSlot::Form => {
            shell.document_edited(cx);
            if let Some(key) = shell.text_inputs.active_form_key()
                && settings_keys::is_transient(key)
            {
                shell.overlays.reset_settings_scroll();
                if key == settings_keys::SHORTCUT_FILTER {
                    shell.overlays.shortcut_conflict = None;
                }
            }
            if slot_ref(shell, slot).is_some_and(|field| field.draft.is_none())
                && shell.text_inputs.active_form_key().is_some_and(|key| {
                    matches!(classify_form_key(key), FormKeyScope::PluginModal(_))
                })
            {
                shell.plugin_modal_draft_changed();
            }
            shell.overlays.dialog_error = None;
        }
    }
    shell.notify_ui(cx);
}

fn on_selection_changed(
    shell: &mut WindowShell,
    slot: ActiveSlot,
    window: &Window,
    cx: &mut Context<WindowShell>,
) {
    if slot == ActiveSlot::Search {
        shell.catalog_ui.dir_focus = None;
    }
    window.notify_text_selection_changed(slot_focus_handle(shell, slot));
    shell.notify_ui(cx);
}

fn exec_select_all(
    shell: &mut WindowShell,
    slot: ActiveSlot,
    w: &Window,
    cx: &mut Context<WindowShell>,
) {
    if slot == ActiveSlot::Form {
        shell.finish_document_composition(cx);
    }
    if let Some(i) = slot_mut(shell, slot) {
        i.select_all();
    }
    on_selection_changed(shell, slot, w, cx);
}

fn clipboard_slot(shell: &mut WindowShell, slot: ActiveSlot) -> Option<&mut TextInputState> {
    #[cfg(any(debug_assertions, feature = "devtools"))]
    if shell.control_preview.is_some() {
        return None;
    }
    slot_mut(shell, slot).filter(|state| state.marked_range.is_none())
}

fn exec_copy(shell: &mut WindowShell, slot: ActiveSlot, cx: &mut Context<WindowShell>) {
    if let Some(state) = clipboard_slot(shell, slot)
        && let Some(text) = state.clipboard_text(true)
    {
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
    }
}

fn exec_cut(shell: &mut WindowShell, slot: ActiveSlot, w: &Window, cx: &mut Context<WindowShell>) {
    if let Some(state) = clipboard_slot(shell, slot)
        && let Some(text) = state.clipboard_text(false)
    {
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
        state.backspace();
        w.notify_text_input_changed(slot_focus_handle(shell, slot));
        on_slot_edited(shell, slot, cx);
    }
}

fn exec_paste(
    shell: &mut WindowShell,
    slot: ActiveSlot,
    w: &Window,
    cx: &mut Context<WindowShell>,
) {
    if let Some(state) = clipboard_slot(shell, slot)
        && let Some(clip) = cx.read_from_clipboard().and_then(|c| c.text())
    {
        state.insert_paste(&clip);
        w.notify_text_input_changed(slot_focus_handle(shell, slot));
        on_slot_edited(shell, slot, cx);
    }
}

fn editor_submit(mode: SubmitKeys, command: bool, shift: bool) -> bool {
    !shift && (command == (mode == SubmitKeys::CommandEnter))
}

fn handle_text_field_key(
    shell: &mut WindowShell,
    kind: &TextFieldKind,
    submit_keys: Option<SubmitKeys>,
    ev: &KeyDownEvent,
    w: &mut Window,
    cx: &mut Context<WindowShell>,
) {
    let slot = match kind {
        TextFieldKind::Search => ActiveSlot::Search,
        TextFieldKind::Palette => ActiveSlot::Palette,
        TextFieldKind::Form { key, .. }
            if shell.text_inputs.active_form_key() == Some(key.as_str()) =>
        {
            ActiveSlot::Form
        }
        TextFieldKind::Form { .. } => return,
    };
    if active_slot(shell, w) != Some(slot) {
        return;
    }
    let ime_marked = slot_ref(shell, slot).is_some_and(|s| s.marked_range.is_some());
    if ime_marked || ev.prefer_character_input {
        return;
    }
    let mods = ev.keystroke.modifiers;
    let key = ev.keystroke.key.as_str();
    #[cfg(any(debug_assertions, feature = "devtools"))]
    if shell.control_preview.is_some()
        && (matches!(key, "escape" | "tab")
            || (submit_keys.is_none() && matches!(key, "enter" | "up" | "down")))
    {
        // The preview root navigates its own examples, outside the workspace.
        return;
    }
    if key == "escape" && slot == ActiveSlot::Form && shell.finish_caption(false, w, cx) {
        cx.stop_propagation();
        return;
    }
    if key == "escape" && slot == ActiveSlot::Form && shell.close_note_find(w, cx) {
        cx.stop_propagation();
        return;
    }
    if let Some(edited) = slot_mut(shell, slot).and_then(|i| i.crop_key(key)) {
        shell.text_inputs.clear_drag();
        if edited {
            w.notify_text_input_changed(slot_focus_handle(shell, slot));
            on_slot_edited(shell, slot, cx);
        } else {
            shell.notify_ui(cx);
        }
        cx.stop_propagation();
        return;
    }
    let secondary = mods.secondary(cx);
    if key == "tab" && !secondary && !mods.alt && WindowShell::is_catalog_field(kind) {
        if mods.shift {
            w.focus_prev(cx);
        } else {
            w.focus_next(cx);
        }
        cx.stop_propagation();
        return;
    }
    if let Some(i) = slot_ref(shell, slot).filter(|i| i.area.is_some()) {
        if !secondary
            && !mods.shift
            && !mods.alt
            && i.slash_menu().is_some()
            && matches!(key, "up" | "down" | "enter" | "escape" | "tab")
        {
            if let Some(input) = slot_mut(shell, slot) {
                input.slash_key(key);
            }
            if matches!(key, "enter" | "escape") {
                w.notify_text_input_changed(slot_focus_handle(shell, slot));
                on_slot_edited(shell, slot, cx);
            } else {
                shell.notify_ui(cx);
            }
            cx.stop_propagation();
            return;
        }
        if key == "tab"
            && !secondary
            && !mods.alt
            && i.is_markdown()
            && slot_mut(shell, slot).is_some_and(|s| s.markdown_tab(mods.shift))
        {
            w.notify_text_input_changed(slot_focus_handle(shell, slot));
            on_slot_edited(shell, slot, cx);
            cx.stop_propagation();
            return;
        }
        let Some(i) = slot_ref(shell, slot) else {
            return;
        };
        let shortcut = i.is_markdown() && secondary && !mods.alt && !mods.shift;
        if shortcut && matches!(key, "b" | "i") {
            use super::kit::text_buffer::markdown::Format;
            if let Some(i) = slot_mut(shell, slot) {
                i.format_markdown(if key == "b" {
                    Format::Bold
                } else {
                    Format::Italic
                });
                w.notify_text_input_changed(slot_focus_handle(shell, slot));
                on_slot_edited(shell, slot, cx);
            }
            cx.stop_propagation();
            return;
        }
        if key == "enter" {
            if secondary {
                if let TextFieldKind::Form {
                    on_enter: Some(cb), ..
                } = kind
                {
                    cb(shell, w, cx);
                }
            } else if let Some(i) = slot_mut(shell, slot) {
                i.newline(mods.shift);
                w.notify_text_input_changed(slot_focus_handle(shell, slot));
                on_slot_edited(shell, slot, cx);
            }
            cx.stop_propagation();
            return;
        }
        if matches!(key, "up" | "down" | "pageup" | "pagedown" | "home" | "end") && !secondary {
            let layout = shell
                .text_inputs
                .active_layout
                .borrow()
                .as_ref()
                .filter(|l| l.matches(slot, shell.text_inputs.active_form_key()))
                .map(|l| l.painted.clone());
            if let Some(layout) = layout
                && let Some(i) = slot_mut(shell, slot)
            {
                let view = layout.projection(i);
                let pos = layout.document_step(i.display_caret_index(view), key);
                i.set_cursor_from_display(pos, view, mods.shift);
                shell.notify_ui(cx);
            }
            cx.stop_propagation();
            return;
        }
        if key == "escape" {
            if let Some(i) = slot_mut(shell, slot)
                && i.is_markdown()
                && !i.selected_range.is_empty()
            {
                i.move_right(false);
                w.notify_text_selection_changed(slot_focus_handle(shell, slot));
                shell.notify_ui(cx);
                cx.stop_propagation();
                return;
            }
            shell.text_inputs.clear_active_form();
            shell.focus_surface(w, cx);
            shell.notify_ui(cx);
            cx.stop_propagation();
            return;
        }
    }
    if let Some(mode) = submit_keys {
        if let TextFieldKind::Form { key: field, .. } = kind
            && !shell.is_form_key_visible(field)
        {
            cx.stop_propagation();
            return;
        }
        if key == "enter" {
            let other_modifier = if IS_MACOS {
                mods.control
            } else {
                mods.platform
            };
            if !mods.alt && !other_modifier && editor_submit(mode, secondary, mods.shift) {
                if !ev.is_held
                    && let TextFieldKind::Form {
                        on_enter: Some(submit),
                        ..
                    } = kind
                {
                    submit(shell, w, cx);
                }
            } else if !mods.control
                && !mods.alt
                && !mods.platform
                && let Some(i) = slot_mut(shell, slot)
            {
                i.insert_paste("\n");
                w.notify_text_input_changed(slot_focus_handle(shell, slot));
                on_slot_edited(shell, slot, cx);
            }
            cx.stop_propagation();
            return;
        }
        let direction = match key {
            "left" if IS_MACOS && mods.platform => Some("home"),
            "right" if IS_MACOS && mods.platform => Some("end"),
            "up" | "down" | "home" | "end" if !mods.platform && !mods.control && !mods.alt => {
                Some(key)
            }
            _ => None,
        };
        if let Some(direction) = direction {
            let layout = shell
                .text_inputs
                .active_layout
                .borrow()
                .as_ref()
                .filter(|layout| layout.matches(slot, shell.text_inputs.active_form_key()))
                .map(|layout| layout.painted.clone());
            if let (Some(painted), Some(i)) = (layout, slot_mut(shell, slot)) {
                painted.navigate(i, direction, mods.shift);
                w.notify_text_selection_changed(slot_focus_handle(shell, slot));
                shell.notify_ui(cx);
            }
            cx.stop_propagation();
            return;
        }
    }
    let edit = match key {
        "a" | "c" | "x" if secondary && !mods.alt && !mods.shift => Some(key),
        "v" if secondary && !mods.alt => Some("v"),
        "z" if secondary && !mods.alt && !mods.shift => Some("undo"),
        "z" if secondary && !mods.alt && mods.shift => Some("redo"),
        "y" if !IS_MACOS && mods.control && !mods.alt && !mods.platform && !mods.shift => {
            Some("redo")
        }
        "insert" if !IS_MACOS && !mods.alt && !mods.platform && mods.control && !mods.shift => {
            Some("c")
        }
        "insert" if !IS_MACOS && !mods.alt && !mods.platform && !mods.control && mods.shift => {
            Some("v")
        }
        "delete" if !IS_MACOS && !mods.alt && !mods.platform && !mods.control && mods.shift => {
            Some("x")
        }
        _ => None,
    };
    if let Some(edit) = edit {
        match edit {
            "a" => exec_select_all(shell, slot, w, cx),
            "c" => exec_copy(shell, slot, cx),
            "x" => exec_cut(shell, slot, w, cx),
            "v" => exec_paste(shell, slot, w, cx),
            "undo" => {
                if slot_mut(shell, slot).is_some_and(TextInputState::undo) {
                    w.notify_text_input_changed(slot_focus_handle(shell, slot));
                    on_slot_edited(shell, slot, cx);
                }
            }
            "redo" => {
                if slot_mut(shell, slot).is_some_and(TextInputState::redo) {
                    w.notify_text_input_changed(slot_focus_handle(shell, slot));
                    on_slot_edited(shell, slot, cx);
                }
            }
            _ => unreachable!("unknown text editing shortcut"),
        }
        cx.stop_propagation();
        return;
    }
    let mac_line_mod = IS_MACOS && mods.platform && !mods.alt && !mods.control;
    let word_mod = if IS_MACOS {
        mods.alt && !mods.platform && !mods.control
    } else {
        mods.control && !mods.alt && !mods.platform
    };
    if mac_line_mod || word_mod {
        let handled = match key {
            "left" => {
                if let Some(i) = slot_mut(shell, slot) {
                    if mac_line_mod {
                        i.move_home(mods.shift);
                    } else {
                        i.move_word_left(mods.shift);
                    }
                    on_selection_changed(shell, slot, w, cx);
                }
                true
            }
            "right" => {
                if let Some(i) = slot_mut(shell, slot) {
                    if mac_line_mod {
                        i.move_end(mods.shift);
                    } else {
                        i.move_word_right(mods.shift);
                    }
                    on_selection_changed(shell, slot, w, cx);
                }
                true
            }
            "backspace" => {
                if let Some(i) = slot_mut(shell, slot) {
                    if mac_line_mod {
                        i.delete_to_start();
                    } else {
                        i.delete_word_back();
                    }
                    w.notify_text_input_changed(slot_focus_handle(shell, slot));
                    on_slot_edited(shell, slot, cx);
                }
                true
            }
            "delete" if word_mod => {
                if let Some(i) = slot_mut(shell, slot) {
                    i.delete_word_forward();
                    w.notify_text_input_changed(slot_focus_handle(shell, slot));
                    on_slot_edited(shell, slot, cx);
                }
                true
            }
            _ => false,
        };
        if handled {
            cx.stop_propagation();
            return;
        }
    }
    if mods.alt || mods.control || mods.platform {
        return;
    }
    match ev.keystroke.key.as_str() {
        "escape" => {
            shell.handle_escape(w, cx);
            cx.stop_propagation();
        }
        "enter" => {
            match kind {
                TextFieldKind::Search => shell.submit_or_open_directory_search(w, cx),
                TextFieldKind::Palette => shell.execute_palette_selected(w, cx),
                TextFieldKind::Form {
                    on_enter: Some(cb), ..
                } => cb(shell, w, cx),
                TextFieldKind::Form { on_enter: None, .. } => {
                    shell.text_inputs.clear_active_form();
                    shell.focus_surface(w, cx);
                    shell.notify_ui(cx);
                }
            }
            cx.stop_propagation();
        }
        "up" | "down" => {
            if super::nav::should_intercept_text_field_nav(
                ime_marked,
                mods.alt,
                mods.control,
                mods.platform,
                key,
            ) && shell.handle_text_field_vertical_nav(
                kind,
                if key == "down" { 1 } else { -1 },
                w,
                cx,
            ) {
                cx.stop_propagation();
            }
        }
        "tab" if matches!(kind, TextFieldKind::Form { .. }) => {
            shell.cycle_form_field(mods.shift, w, cx);
            cx.stop_propagation();
        }
        "backspace" | "delete" => {
            if let Some(i) = slot_mut(shell, slot) {
                if ev.keystroke.key == "backspace" {
                    i.backspace();
                } else {
                    i.delete_forward();
                }
                w.notify_text_input_changed(slot_focus_handle(shell, slot));
                on_slot_edited(shell, slot, cx);
            }
            cx.stop_propagation();
        }
        "left" | "right" | "home" | "end" => {
            if let Some(i) = slot_mut(shell, slot) {
                match ev.keystroke.key.as_str() {
                    "left" => i.move_left(mods.shift),
                    "right" => i.move_right(mods.shift),
                    "home" => i.move_home(mods.shift),
                    _ => i.move_end(mods.shift),
                }
                on_selection_changed(shell, slot, w, cx);
            }
            cx.stop_propagation();
        }
        _ => {}
    }
}

impl EntityInputHandler for WindowShell {
    fn text_for_range(
        &mut self,
        r16: Range<usize>,
        adj: &mut Option<Range<usize>>,
        w: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let i = slot_ref(self, active_slot(self, w)?)?;
        i.native_text_for_range(r16, adj)
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        w: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let i = slot_ref(self, active_slot(self, w)?)?;
        Some(UTF16Selection {
            range: i.range_to_utf16(&i.selected_range),
            reversed: i.selection_reversed,
        })
    }

    fn marked_text_range(&self, w: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let i = slot_ref(self, active_slot(self, w)?)?;
        i.marked_range.as_ref().map(|r| i.range_to_utf16(r))
    }

    fn unmark_text(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(s) = active_slot(self, w)
            && slot_mut(self, s).is_some_and(TextInputState::finish_composition)
        {
            on_slot_edited(self, s, cx);
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = active_slot(self, w) else {
            return;
        };
        if let Some(i) = slot_mut(self, s) {
            i.replace_utf16(range, text);
        }
        on_slot_edited(self, s, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        sel: Option<Range<usize>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = active_slot(self, w) else {
            return;
        };
        if let Some(i) = slot_mut(self, s) {
            i.replace_and_mark_utf16(range, text, sel);
        }
        on_slot_edited(self, s, cx);
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        w: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let slot = active_slot(self, w)?;
        let state = slot_ref(self, slot)?;
        let layout = self.text_inputs.active_layout.borrow();
        let Some(layout) = layout
            .as_ref()
            .filter(|l| l.matches(slot, self.text_inputs.active_form_key()))
        else {
            return Some(bounds);
        };
        let range_u8 = state.range_from_utf16(&range_utf16);
        let display_range = state.display_range(&range_u8, layout.painted.projection(state));
        Some(layout.painted.range_bounds(
            display_range,
            state.draft.as_ref().is_some_and(|draft| draft.upstream),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point_px: Point<Pixels>,
        w: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let slot = active_slot(self, w)?;
        let state = slot_ref(self, slot)?;
        let layout = self.text_inputs.active_layout.borrow();
        if let Some(layout) = layout
            .as_ref()
            .filter(|l| l.matches(slot, self.text_inputs.active_form_key()))
        {
            let (display_idx, _) = layout.painted.hit(point_px);
            let content_idx =
                state.content_offset_from_display(display_idx, layout.painted.projection(state));
            return Some(state.offset_to_utf16(content_idx));
        }
        Some(state.offset_to_utf16(state.text().len()))
    }

    fn accepts_text_input(&self, w: &mut Window, _: &mut Context<Self>) -> bool {
        active_slot(self, w)
            .and_then(|s| slot_ref(self, s))
            .is_some_and(|i| i.area.as_ref().is_none_or(|a| !a.read_only))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiline_submit_shortcut_is_unambiguous() {
        assert!(editor_submit(SubmitKeys::CommandEnter, true, false));
        assert!(!editor_submit(SubmitKeys::CommandEnter, false, false));
        assert!(editor_submit(SubmitKeys::Enter, false, false));
        assert!(!editor_submit(SubmitKeys::Enter, false, true));
        assert!(!editor_submit(SubmitKeys::CommandEnter, true, true));
    }

    use crate::ui::{
        kit::text_buffer::TextInputState,
        overlays::OverlayState,
        state::{
            BuiltinDialog, ContextMenu, ContextTarget, EscapeStep, OverlayFocus, PluginFormLayer,
            PopoverKind, SettingsTab,
        },
    };

    #[test]
    fn overlay_returns_to_the_edited_field_without_reviving_its_previous_composition() {
        let mut inputs = TextInputBuffers::default();
        let mut overlays = OverlayState::default();
        let key = "doc:5";
        let player = gpui::WindowId::from(1_u64);
        let mut field = TextInputState::document("一二三".into(), false, 64);
        field.area.as_mut().unwrap().revision = 1;
        inputs.form_fields.insert(key.into(), field);
        inputs.select_form(key.into(), Some(player));
        inputs.active_form_mut().unwrap().backspace();
        assert_eq!(inputs.form_fields[key].text(), "一二");
        inputs
            .active_form_mut()
            .unwrap()
            .replace_and_mark_utf16(None, "四", None);
        overlays.open_context_menu(ContextMenu {
            child: None,
            pos: Default::default(),
            target: ContextTarget::Viewport,
        });
        overlays
            .focus
            .capture(&mut inputs, false, false, true, false);
        assert_eq!(inputs.form_fields[key].text(), "一二四");
        assert_eq!(inputs.form_fields[key].area.as_ref().unwrap().revision, 3);
        assert!(!inputs.clear_form_in_window(player));
        assert_eq!(
            overlays.dismiss_next_escape(&mut inputs, PluginFormLayer::None, false, false),
            EscapeStep::CloseContextMenu
        );
        let target = overlays
            .focus
            .release(false, false, false, true, None)
            .unwrap();
        let FocusTarget::Form(restored) = target.validated(&inputs, false, false, |k| k == key)
        else {
            panic!("the editor must receive the next key");
        };
        inputs.select_form(restored, Some(player));
        inputs.active_form_mut().unwrap().replace_utf16(None, " ");
        assert_eq!(inputs.form_fields[key].text(), "一二四 ");
        assert!(inputs.form_fields[key].marked_range.is_none());
        assert_eq!(
            overlays.focus.release(false, false, false, true, None),
            None
        );
    }

    #[test]
    fn menus_and_palette_keep_the_original_search_through_replacements() {
        let mut overlays = OverlayState::default();
        let mut inputs = TextInputBuffers::default();
        inputs.search_open = true;
        inputs.search_input.replace_and_mark_utf16(None, "中", None);
        overlays.open_context_menu(ContextMenu {
            child: None,
            pos: Default::default(),
            target: ContextTarget::Viewport,
        });
        overlays
            .focus
            .capture(&mut inputs, true, false, false, false);
        assert!(inputs.search_input.marked_range.is_none());
        overlays.toggle_popover(PopoverKind::More);
        overlays.toggle_popover(PopoverKind::Speed);
        assert_eq!(
            overlays
                .focus
                .release(overlays.has_menu_or_modal(), false, false, true, None),
            None
        );
        assert!(overlays.toggle_palette());
        overlays
            .focus
            .capture(&mut inputs, false, false, false, false);
        assert!(!inputs.sync_plugin_modal(None));
        assert_eq!(
            overlays.dismiss_next_escape(&mut inputs, PluginFormLayer::None, false, true),
            EscapeStep::ClosePalette
        );
        let target = overlays
            .focus
            .release(overlays.has_menu_or_modal(), false, false, true, None)
            .unwrap();
        assert_eq!(
            target.validated(&inputs, true, false, |_| false),
            FocusTarget::Search
        );
        inputs.search_input.replace_utf16(None, "文");
        assert_eq!(inputs.search_input.text(), "中文");
        assert!(!overlays.focus.active());
    }

    #[test]
    fn dismissal_never_reclaims_another_field_or_a_different_handle() {
        for (owns_handle, key) in [(false, None), (true, Some("sb:demo:b"))] {
            let mut overlays = OverlayState::default();
            let mut inputs = TextInputBuffers::default();
            for field in ["sb:demo:a", "sb:demo:b"] {
                inputs
                    .form_fields
                    .insert(field.into(), TextInputState::default());
            }
            inputs.select_form("sb:demo:a".into(), None);
            overlays
                .focus
                .capture(&mut inputs, false, false, true, false);
            overlays.open_dialog(BuiltinDialog::OpenUrl);
            if let Some(key) = key {
                inputs.select_form(key.to_owned(), None);
            }
            assert!(!inputs.sync_plugin_modal(None));
            assert_eq!(
                overlays.dismiss_next_escape(&mut inputs, PluginFormLayer::None, false, false),
                EscapeStep::CloseBuiltinDialog
            );
            assert_eq!(inputs.active_form_key(), key);
            assert_eq!(
                overlays
                    .focus
                    .release(false, false, false, owns_handle, inputs.active_form_key()),
                None
            );
            assert!(!overlays.focus.active());
        }
    }

    #[test]
    fn dismissing_player_menu_keeps_newer_settings_field() {
        let mut focus = OverlayFocus::default();
        let mut inputs = TextInputBuffers::default();
        let key = "modal:iris.webdav:webdav.add:name";
        inputs
            .form_fields
            .insert(key.into(), TextInputState::default());
        inputs.select_form(key.into(), None);
        focus.capture(&mut inputs, false, false, true, false);
        inputs.select_form(settings_keys::UI_FONT.into(), None);

        // The player still owns the overlay handle, but has no focused field.
        let target = focus.release(false, false, false, true, None).unwrap();
        assert_eq!(
            target.validated(&inputs, false, false, |_| true),
            FocusTarget::Viewport
        );
        assert_eq!(inputs.active_form_key(), Some(settings_keys::UI_FONT));
    }

    #[test]
    fn recorder_escape_resumes_the_filter_only_while_its_page_is_visible() {
        for tab in [SettingsTab::Shortcuts, SettingsTab::General] {
            let mut overlays = OverlayState {
                settings_open: true,
                settings_tab: SettingsTab::Shortcuts,
                ..Default::default()
            };
            let mut inputs = TextInputBuffers::default();
            overlays
                .focus
                .capture(&mut inputs, false, false, false, false);
            let key = settings_keys::SHORTCUT_FILTER;
            inputs
                .form_fields
                .insert(key.into(), TextInputState::with_text("pause"));
            inputs.select_form(key.into(), None);
            overlays
                .focus
                .capture(&mut inputs, false, false, true, false);
            overlays.recording_shortcut = Some(crate::ui::state::RecordingShortcut {
                target_id: "toggle_pause".into(),
                mode: iris_app::ShortcutRecordMode::Replace(None),
            });
            assert!(
                overlays
                    .focus
                    .release(true, false, overlays.is_recording(true), false, None)
                    .is_none()
            );
            assert_eq!(
                overlays.dismiss_settings_escape(&mut inputs),
                EscapeStep::CancelRecording
            );
            overlays.settings_tab = tab;
            let target = overlays
                .focus
                .release(
                    overlays.settings_open,
                    false,
                    overlays.is_recording(true),
                    true,
                    None,
                )
                .unwrap();
            assert_eq!(
                target.validated(&inputs, false, false, |key| overlays
                    .is_settings_form_key_visible(key, false)),
                if tab == SettingsTab::Shortcuts {
                    FocusTarget::Form(key.into())
                } else {
                    FocusTarget::Viewport
                }
            );
            assert_eq!(inputs.form_fields[key].text(), "pause");
        }
    }

    #[test]
    fn cancelling_consent_after_refresh_respects_the_current_plugin_field() {
        use iris_api::{PluginModal, Widget};

        let modal = PluginModal {
            id: "login".into(),
            title: "Login".into(),
            subtitle: None,
            widgets: ["account", "server"]
                .map(|id| Widget::Input {
                    id: id.into(),
                    label: None,
                    value: String::new(),
                    placeholder: String::new(),
                    secret: false,
                    action_id: None,
                    visible_when: None,
                })
                .into(),
            submit_label: None,
            cancel_label: None,
            timer: None,
            width: None,
            max_height: None,
            hide_footer: false,
            secondary_actions: Vec::new(),
            status: None,
        };
        let mut inputs = TextInputBuffers::default();
        let mut focus = OverlayFocus::default();
        focus.capture(&mut inputs, false, false, false, false);
        assert!(inputs.sync_plugin_modal(Some(("demo", &modal, 1))));
        let account = inputs.take_active_form().unwrap();
        let server = "modal:demo:login:server";
        for moved in [false, true] {
            inputs.select_form(server.into(), None);
            focus.capture(&mut inputs, false, false, true, true);
            assert_eq!(focus.release(true, true, false, true, None), None);
            if moved {
                inputs.select_form(account.clone(), None);
            }
            assert!(!inputs.sync_plugin_modal(Some(("demo", &modal, 1))));
            let target = focus.release(true, false, false, true, inputs.active_form_key());
            assert_eq!(target, (!moved).then(|| FocusTarget::Form(server.into())));
            assert_eq!(inputs.active_form_key(), moved.then_some(account.as_str()));
        }
    }

    #[test]
    fn dialog_resumes_visible_settings_field_and_rejects_stale_origins() {
        let mut overlays = OverlayState::default();
        let mut inputs = TextInputBuffers::default();
        inputs.search_open = true;
        overlays.settings_open = true;
        overlays
            .focus
            .capture(&mut inputs, true, false, false, false);
        let field = settings_keys::GLOBAL_SEARCH;
        inputs
            .form_fields
            .insert(field.into(), TextInputState::with_text("keep"));
        inputs.select_form(field.into(), None);
        overlays
            .focus
            .capture(&mut inputs, false, false, true, false);
        overlays.open_dialog_over_settings(BuiltinDialog::InstallGithubPlugin);
        inputs.select_form(dialog_keys::GITHUB_PLUGIN_SPEC.into(), None);
        assert_eq!(
            overlays.dismiss_settings_escape(&mut inputs),
            EscapeStep::CloseBuiltinDialog
        );
        let target = overlays
            .focus
            .release(
                overlays.settings_open,
                false,
                overlays.dialog.is_some(),
                true,
                inputs.active_form_key(),
            )
            .unwrap();
        assert_eq!(
            target.validated(&inputs, false, false, |key| overlays
                .is_settings_form_key_visible(key, true)),
            FocusTarget::Form(field.into())
        );
        overlays.close_settings();
        let target = overlays
            .focus
            .release(overlays.settings_open, false, false, true, None)
            .unwrap();
        assert_eq!(
            target.validated(&inputs, false, false, |_| true),
            FocusTarget::Viewport
        );
        inputs.form_fields.remove(field);
        assert_eq!(
            FocusTarget::Form(field.into()).validated(&inputs, true, false, |_| true),
            FocusTarget::Viewport
        );
    }

    #[test]
    fn trusted_workbench_modal_keeps_covered_settings_field_parked_until_dismissed() {
        let mut overlays = OverlayState {
            settings_open: true,
            ..Default::default()
        };
        let mut inputs = TextInputBuffers::default();
        // 1. Settings opens (establishing `origin`), then user focuses Global Search.
        overlays
            .focus
            .capture(&mut inputs, false, false, false, false);
        let field = settings_keys::GLOBAL_SEARCH;
        inputs
            .form_fields
            .insert(field.into(), TextInputState::with_text("query"));
        inputs.select_form(field.into(), None);

        // 2. The workbench can reconcile focus before any plugin focus sync.
        // Capture the search field once, before visibility checks clear its key.
        let has_trusted_modal = true;
        let blocking = overlays.settings_open || has_trusted_modal;
        assert!(!overlays.focus.needs_capture(blocking, false, false));
        assert!(
            overlays
                .focus
                .needs_capture(blocking, has_trusted_modal, false)
        );
        overlays
            .focus
            .capture(&mut inputs, false, false, true, has_trusted_modal);
        assert!(inputs.active_form_key().is_none());
        assert!(
            !overlays
                .focus
                .needs_capture(blocking, has_trusted_modal, true)
        );
        assert_eq!(
            overlays.focus.release(
                blocking,
                has_trusted_modal,
                overlays.dialog.is_some(),
                true,
                None
            ),
            None
        );
        assert!(overlays.focus.active());

        // 3. Once the trusted workbench modal closes, focus returns cleanly to Settings search.
        let has_trusted_modal = false;
        let blocking = overlays.settings_open || has_trusted_modal;
        let target = overlays
            .focus
            .release(
                blocking,
                has_trusted_modal,
                overlays.dialog.is_some(),
                true,
                None,
            )
            .expect("restores covered settings field");
        assert_eq!(
            target.validated(&inputs, false, false, |key| {
                !has_trusted_modal && overlays.is_settings_form_key_visible(key, true)
            }),
            FocusTarget::Form(field.into())
        );
    }

    #[test]
    fn trusted_modal_preserves_and_restores_builtin_dialog_and_palette_focus() {
        // 1. BuiltinDialog unprefixed keys (`url`, `preset_name`, etc.) survive TrustedModal.
        for key in [
            dialog_keys::URL,
            dialog_keys::JUMP_TIME,
            dialog_keys::MARKER_LABEL,
            dialog_keys::GITHUB_PLUGIN_SPEC,
            dialog_keys::PRESET_NAME,
            dialog_keys::PRESET_DESC,
        ] {
            let mut overlays = OverlayState::default();
            let mut inputs = TextInputBuffers::default();
            overlays.open_dialog(BuiltinDialog::OpenUrl);
            overlays
                .focus
                .capture(&mut inputs, false, false, false, false);
            inputs
                .form_fields
                .insert(key.into(), TextInputState::with_text("draft"));
            inputs.select_form(key.into(), None);

            // Trusted modal arrives over the BuiltinDialog.
            overlays
                .focus
                .capture(&mut inputs, false, false, true, true);
            assert!(inputs.active_form_key().is_none());
            assert_eq!(overlays.focus.release(true, true, true, true, None), None);

            // Trusted modal closes while BuiltinDialog is still open -> restores dialog key!
            let restored = overlays
                .focus
                .release(true, false, true, true, None)
                .expect("restores covered dialog input");
            assert_eq!(restored, FocusTarget::Form(key.into()));
        }

        // 2. Command Palette focus survives TrustedModal arrival & dismissal.
        let mut overlays = OverlayState::default();
        let mut inputs = TextInputBuffers::default();
        assert!(overlays.toggle_palette());
        overlays
            .focus
            .capture(&mut inputs, false, false, false, false);
        inputs
            .palette_input
            .replace_and_mark_utf16(None, "zh", None);

        overlays
            .focus
            .capture(&mut inputs, false, true, false, true);
        assert!(inputs.palette_input.marked_range.is_none());
        assert_eq!(overlays.focus.release(true, true, false, true, None), None);

        let restored = overlays
            .focus
            .release(true, false, false, true, None)
            .expect("restores covered palette focus");
        assert_eq!(
            restored.validated(&inputs, false, overlays.palette_open, |_| false),
            FocusTarget::Palette
        );

        // 3. 3-level stack: Settings -> BuiltinDialog -> TrustedModal unwinds step-by-step.
        let mut overlays = OverlayState {
            settings_open: true,
            ..Default::default()
        };
        let mut inputs = TextInputBuffers::default();
        overlays
            .focus
            .capture(&mut inputs, false, false, false, false);
        inputs.form_fields.insert(
            settings_keys::GLOBAL_SEARCH.into(),
            TextInputState::with_text("q"),
        );
        inputs.select_form(settings_keys::GLOBAL_SEARCH.into(), None);
        overlays
            .focus
            .capture(&mut inputs, false, false, true, false);
        overlays.open_dialog_over_settings(BuiltinDialog::InstallGithubPlugin);
        inputs.form_fields.insert(
            dialog_keys::GITHUB_PLUGIN_SPEC.into(),
            TextInputState::with_text("owner/repo"),
        );
        inputs.select_form(dialog_keys::GITHUB_PLUGIN_SPEC.into(), None);

        // TrustedModal covers BuiltinDialog.
        overlays
            .focus
            .capture(&mut inputs, false, false, true, true);
        // TrustedModal closes -> restores BuiltinDialog field while dialog is open.
        assert_eq!(
            overlays.focus.release(true, false, true, true, None),
            Some(FocusTarget::Form(dialog_keys::GITHUB_PLUGIN_SPEC.into()))
        );
        // BuiltinDialog closes -> restores Settings search field!
        assert!(overlays.close_dialog(&mut inputs));
        assert_eq!(
            overlays.focus.release(true, false, false, true, None),
            Some(FocusTarget::Form(settings_keys::GLOBAL_SEARCH.into()))
        );
        // Settings closes -> restores Viewport origin!
        overlays.close_settings();
        assert_eq!(
            overlays.focus.release(false, false, false, true, None),
            Some(FocusTarget::Viewport)
        );
    }
}
