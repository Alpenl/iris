//! Host built-in modal dialogs (`OpenUrl`, `JumpToTime`, `EditTimeMarker`,
//! `InstallGithubPlugin`, and `ConfirmUninstallPlugin`) built on `kit::modal` and `kit::text_field`,
//! plus Tab field cycling across plugin modals.

use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Context, Div, Entity, IntoElement, ParentElement, Pixels, Rgba, SharedString,
    Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_core::locale::UiLocale;
use iris_core::player::{format_time, parse_jump_timestamp};
use iris_core::portable_import::{
    PortableImportCandidate, PortableImportDecision, PortableImportError, PortableProfileFile,
    record_portable_import_decision_in,
};
use iris_core::preset::PresetCaptureScope;
use iris_core::store::{AnnotationEdit, ColorLabel, TimeMarker};

use super::WindowShell;
use super::kit::form::{checkbox, chip_button};
use super::kit::modal::{ModalCallback, ModalShellSpec, modal_shell};
use super::kit::text_field::{
    FormEnterCallback, TextFieldKind, TextFieldSpec, TextInputState, render_text_field,
};
use super::kit::{badge_pill, ellipsis_text, hstack};
use super::plugin_runtime::annotations::{COLOR_LABELS, color_label_opt_name};
use super::state::{BuiltinDialog, PortableImportPromptMode, dialog_keys, settings_keys};
use super::strings::presets as p_str;
use super::strings::settings::backup as s_bk;
use super::views::model_listener;
use super::window_manager::WindowManager;
use crate::theme::{ThemeFonts, ThemeTokens};

impl WindowShell {
    pub(super) fn is_confirming(&self, key: &str) -> bool {
        self.overlays.is_confirming(key, Instant::now())
    }

    pub(super) fn is_confirming_parts(&self, parts: &[&str]) -> bool {
        self.overlays.is_confirming_parts(parts, Instant::now())
    }

    /// Two-click inline confirmation guard for destructive actions (3s auto-reset).
    pub(super) fn confirm_destructive(
        &mut self,
        key: impl Into<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = key.into();
        let now = Instant::now();
        let ttl = Duration::from_secs(3);
        if self.overlays.confirm_or_arm(key.clone(), now, ttl) {
            self.notify_ui(cx);
            return true;
        }
        self.overlays.pending_confirm_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ttl).await;
            let _ = this.update(cx, |this, cx| {
                if this
                    .overlays
                    .pending_confirm
                    .as_ref()
                    .is_some_and(|(k, until)| k == &key && Instant::now() >= *until)
                {
                    this.overlays.clear_pending_confirm();
                    this.notify_ui(cx);
                }
            });
        }));
        self.notify_ui(cx);
        false
    }

    pub(super) fn form_value(&self, key: &str) -> &str {
        self.text_inputs
            .form_fields
            .get(key)
            .map_or("", TextInputState::text)
    }

    pub(super) fn set_form_value(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.text_inputs
            .form_fields
            .insert(key.into(), TextInputState::with_text(value));
    }

    pub(in crate::ui) fn open_builtin_dialog(
        &mut self,
        dialog: BuiltinDialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlays.dialog.is_some() || !self.can_open_host_modal() {
            return;
        }
        if self.is_settings_window(window) {
            self.open_builtin_dialog_on_window(dialog, true, window, cx);
            return;
        }
        let from_companion = !self.is_player_window(window);
        if from_companion && self.text_inputs.form_belongs_here(window) {
            self.text_inputs.clear_active_form();
        }
        self.on_player_window(Some(window), cx, move |this, player_win, cx| {
            if this.overlays.dialog.is_some() || !this.can_open_host_modal() {
                return;
            }
            if from_companion {
                player_win.activate_window();
            }
            this.open_builtin_dialog_on_window(dialog, false, player_win, cx);
        });
    }

    fn open_builtin_dialog_on_window(
        &mut self,
        dialog: BuiltinDialog,
        in_settings: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_inline_plugin_form(Some(window), cx);
        self.begin_overlay_focus(window, cx);
        let initial_field = match &dialog {
            BuiltinDialog::OpenUrl => {
                self.set_form_value(dialog_keys::URL, "");
                self.set_form_value(dialog_keys::URL_RESOLVER, "auto");
                Some(dialog_keys::URL)
            }
            BuiltinDialog::JumpToTime => {
                let cur = format_time(self.playback_view().state().time_pos);
                self.set_form_value(dialog_keys::JUMP_TIME, cur);
                if let Some(st) = self.text_inputs.form_fields.get_mut(dialog_keys::JUMP_TIME) {
                    st.select_all();
                }
                Some(dialog_keys::JUMP_TIME)
            }
            BuiltinDialog::EditTimeMarker { label, .. } => {
                self.set_form_value(dialog_keys::MARKER_LABEL, label.as_str());
                if let Some(st) = self
                    .text_inputs
                    .form_fields
                    .get_mut(dialog_keys::MARKER_LABEL)
                {
                    st.select_all();
                }
                Some(dialog_keys::MARKER_LABEL)
            }
            BuiltinDialog::InstallGithubPlugin => {
                self.set_form_value(dialog_keys::GITHUB_PLUGIN_SPEC, "");
                Some(dialog_keys::GITHUB_PLUGIN_SPEC)
            }
            BuiltinDialog::ConfirmUninstallPlugin { .. }
            | BuiltinDialog::PortableConfigImport { .. } => None,
            BuiltinDialog::SavePreset { .. } => {
                self.set_form_value(dialog_keys::PRESET_NAME, "");
                self.set_form_value(dialog_keys::PRESET_DESC, "");
                Some(dialog_keys::PRESET_NAME)
            }
            BuiltinDialog::EditPreset { id } => {
                let (name, desc) = self
                    .app
                    .find_preset(id)
                    .map(|p| (p.name, p.description))
                    .unwrap_or_default();
                self.set_form_value(dialog_keys::PRESET_NAME, name);
                self.set_form_value(dialog_keys::PRESET_DESC, desc);
                if let Some(st) = self
                    .text_inputs
                    .form_fields
                    .get_mut(dialog_keys::PRESET_NAME)
                {
                    st.select_all();
                }
                Some(dialog_keys::PRESET_NAME)
            }
        };
        if in_settings {
            self.overlays
                .open_dialog_over_settings_with_inputs(dialog, &mut self.text_inputs);
        } else {
            let was_dir_open = self.overlays.dir_popup.is_open();
            self.overlays
                .open_dialog_with_inputs(dialog, &mut self.text_inputs);
            self.finish_overlay_transition_from_dir_popup(was_dir_open, false, Some(window), cx);
        }
        // begin_overlay_focus already parked this window's field. A confirmation
        // without a text input must leave the other window's field alone.
        if let Some(key) = initial_field {
            self.text_inputs.active_form_key = Some(key.into());
            self.text_inputs.focus_active_form(window, cx);
        }
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn record_portable_startup_declined(&self, target_dir: &Path) {
        if let Err(err) =
            record_portable_import_decision_in(target_dir, PortableImportDecision::Declined)
        {
            log::warn!("recording portable startup decline failed: {err}");
        }
    }

    fn dismiss_builtin_dialog_only(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlays.close_dialog(&mut self.text_inputs) {
            self.reconcile_input_focus(window, cx);
            self.touch_dock_if_visible(cx);
            self.notify_ui(cx);
        }
    }

    fn close_builtin_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(BuiltinDialog::PortableConfigImport {
            mode: PortableImportPromptMode::Startup,
            candidate,
        }) = &self.overlays.dialog
        {
            let target_dir = candidate.target_dir.clone();
            self.record_portable_startup_declined(&target_dir);
        }
        self.dismiss_builtin_dialog_only(window, cx);
    }

    fn builtin_dialog_for(&self, window: &Window) -> Option<&BuiltinDialog> {
        self.overlays
            .dialog
            .as_ref()
            .filter(|_| self.overlays.dialog_in_settings == self.is_settings_window(window))
    }

    pub(super) fn cycle_form_field(
        &mut self,
        reverse: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modal_targets = |shell: &WindowShell| -> Vec<(String, Option<usize>)> {
            let Some((pid, modal)) = shell.plugins().window().active_modal() else {
                return Vec::new();
            };
            shell.text_inputs.modal_input_targets(pid, modal)
        };
        // Only cycle through inputs mounted in the window that received Tab.
        let settings = self.is_settings_window(window);
        let targets = if !settings && self.has_floating_plugin_modal() {
            modal_targets(self)
        } else if matches!(
            self.builtin_dialog_for(window),
            Some(BuiltinDialog::SavePreset { .. } | BuiltinDialog::EditPreset { .. })
        ) {
            vec![
                (dialog_keys::PRESET_NAME.into(), None),
                (dialog_keys::PRESET_DESC.into(), None),
            ]
        } else if settings {
            if !self.is_form_key_visible(settings_keys::UI_FONT)
                || self.text_inputs.active_form_key.as_deref() == Some(settings_keys::GLOBAL_SEARCH)
            {
                return;
            }
            let ui_seed = self.settings().ui_font.clone();
            let mono_seed = self.settings().mono_font.clone();
            self.text_inputs
                .form_fields
                .entry(settings_keys::UI_FONT.into())
                .or_insert_with(|| TextInputState::with_text(ui_seed));
            self.text_inputs
                .form_fields
                .entry(settings_keys::MONO_FONT.into())
                .or_insert_with(|| TextInputState::with_text(mono_seed));
            vec![
                (settings_keys::UI_FONT.into(), None),
                (settings_keys::MONO_FONT.into(), None),
            ]
        } else if self.is_active_plugin_modal_inline()
            && !self.overlays.has_menu_or_modal()
            && self.inline_form_tabs_here(window)
        {
            modal_targets(self)
        } else if self.text_inputs.form_focused_here(window)
            && let Some(key) = self.text_inputs.active_form_key.as_ref()
        {
            self.panel_tab_targets(key)
        } else {
            Vec::new()
        };
        if targets.is_empty() {
            return;
        }
        let cur = self
            .text_inputs
            .active_form_key
            .as_ref()
            .and_then(|k| targets.iter().position(|(x, _)| x == k));
        let next = match cur {
            Some(ix) => {
                if targets.len() < 2 {
                    if let Some(scroll_ix) = targets[ix].1 {
                        self.text_inputs.modal_scroll.scroll_to_item(scroll_ix);
                    }
                    return;
                }
                let delta: isize = if reverse { -1 } else { 1 };
                (ix as isize + delta).rem_euclid(targets.len() as isize) as usize
            }
            None => {
                if reverse {
                    targets.len() - 1
                } else {
                    0
                }
            }
        };
        let (key, scroll_ix) = &targets[next];
        self.text_inputs.active_form_key = Some(key.clone());
        self.text_inputs.focus_active_form(window, cx);
        if let Some(ix) = *scroll_ix {
            self.text_inputs.modal_scroll.scroll_to_item(ix);
        }
        self.notify_ui(cx);
    }

    pub(super) fn submit_builtin_dialog(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.overlays.dialog.clone() else {
            return;
        };
        let loc = self.ui_locale();
        match dialog {
            BuiltinDialog::OpenUrl => {
                let url = self.form_value(dialog_keys::URL).trim().to_string();
                if url.is_empty() {
                    self.overlays.dialog_error = Some(
                        loc.pick("请输入网络流或媒体地址", "Enter a stream or media URL")
                            .into(),
                    );
                    self.notify_ui(cx);
                    return;
                }
                let resolver = self.form_value(dialog_keys::URL_RESOLVER).to_owned();
                if self.window_occupancy().is_protected() {
                    let trimmed = url.trim();
                    if trimmed.is_empty() {
                        self.overlays.dialog_error = Some(
                            loc.pick("请输入要打开的媒体或网页地址", "Enter a media or page URL")
                                .into(),
                        );
                        self.notify_ui(cx);
                        return;
                    }
                    let direct_only = resolver == "direct"
                        || (resolver == "auto"
                            && self
                                .plugins()
                                .window()
                                .url_resolvers(Some(trimmed))
                                .is_empty());
                    if direct_only
                        && matches!(
                            iris_app::parse_direct_stream_input(loc, trimmed, None),
                            iris_app::DirectStreamTarget::Empty
                                | iris_app::DirectStreamTarget::InvalidScheme
                        )
                    {
                        self.overlays.dialog_error = Some(
                            loc.pick(
                                "仅支持合法的 http:// 或 https:// 媒体地址",
                                "Only valid http:// or https:// media URLs are supported",
                            )
                            .into(),
                        );
                        self.notify_ui(cx);
                        return;
                    }
                    let wid = self.window_id;
                    let url_owned = url;
                    let resolver_owned = resolver;
                    cx.defer(move |cx| {
                        WindowManager::route_open_user_url_from_window(
                            wid,
                            iris_app::OpenOrigin::InAppExplicit,
                            url_owned,
                            resolver_owned,
                            cx,
                        );
                    });
                } else if !self.open_user_url(&url, &resolver, cx) {
                    return;
                }
                self.close_builtin_dialog(w, cx);
            }
            BuiltinDialog::JumpToTime => {
                let raw = self.form_value(dialog_keys::JUMP_TIME).trim().to_string();
                let (cur_pos, duration, is_live) = {
                    let st = self.playback_view().state();
                    (st.time_pos, st.duration, st.is_live)
                };
                if is_live || !duration.is_finite() || duration <= 0. {
                    self.overlays.dialog_error = Some(
                        loc.pick(
                            "当前媒体不支持按时间跳转",
                            "Current media does not support seeking to time",
                        )
                        .into(),
                    );
                    self.notify_ui(cx);
                    return;
                }
                let Some(target) = parse_jump_timestamp(&raw, cur_pos, duration) else {
                    self.overlays.dialog_error = Some(
                        loc.pick(
                            "时间格式无效或超出时长（支持 90、01:30、1:02:03、45%、+30、-15）",
                            "Invalid or out-of-range time (use 90, 01:30, 1:02:03, 45%, +30, -15)",
                        )
                        .into(),
                    );
                    self.notify_ui(cx);
                    return;
                };
                self.close_builtin_dialog(w, cx);
                let out = self.app.seek_absolute(target);
                let ok = out.error.is_none();
                self.apply_playback_action(out, cx);
                if ok {
                    let prefix = loc.pick("跳转至", "Seek");
                    self.show_osd(format!("{prefix} · {}", format_time(target)), cx);
                }
                self.notify_ui(cx);
            }
            BuiltinDialog::EditTimeMarker {
                id,
                position_ms,
                color,
                ..
            } => {
                let raw = self
                    .form_value(dialog_keys::MARKER_LABEL)
                    .trim()
                    .to_string();
                let label = if raw.is_empty() {
                    format_time(position_ms as f64 / 1000.)
                } else {
                    raw
                };
                if label.len() > 256 {
                    self.overlays.dialog_error = Some(
                        loc.pick(
                            "标记说明不能超过 256 字节",
                            "Marker label cannot exceed 256 bytes",
                        )
                        .into(),
                    );
                    self.notify_ui(cx);
                    return;
                }
                if label.chars().any(|c| {
                    (c.is_control() && c != '\n' && c != '\t') || iris_core::text::is_bidi_format(c)
                }) {
                    self.overlays.dialog_error = Some(
                        loc.pick(
                            "标记说明包含不允许的控制字符",
                            "Marker label contains disallowed control characters",
                        )
                        .into(),
                    );
                    self.notify_ui(cx);
                    return;
                }
                let marker = TimeMarker {
                    id,
                    position_ms,
                    label,
                    color,
                };
                self.close_builtin_dialog(w, cx);
                self.native_annotation(Some(AnnotationEdit::UpsertMarker { marker }), cx);
            }
            BuiltinDialog::InstallGithubPlugin => {
                let spec = self
                    .form_value(dialog_keys::GITHUB_PLUGIN_SPEC)
                    .trim()
                    .to_string();
                let wid = self.window_id;
                match self.app.install_plugin_from_github(&spec) {
                    Ok(out) => {
                        self.close_builtin_dialog(w, cx);
                        self.apply_plugin_outcome(out, Some(w), cx);
                        cx.defer(move |cx| WindowManager::broadcast_github_mirror(wid, cx));
                    }
                    Err(err) => {
                        self.overlays.dialog_error = Some(err.into());
                        self.notify_ui(cx);
                    }
                }
            }
            BuiltinDialog::ConfirmUninstallPlugin {
                plugin_id,
                keep_data,
                ..
            } => {
                self.close_builtin_dialog(w, cx);
                self.uninstall_plugin(&plugin_id, keep_data, cx);
            }
            BuiltinDialog::SavePreset { scope } => {
                let name = self.form_value(dialog_keys::PRESET_NAME).trim().to_string();
                let desc = self.form_value(dialog_keys::PRESET_DESC).trim().to_string();
                if let Some(err) = validate_preset_form(loc, &name, &desc, Some(scope)) {
                    self.overlays.dialog_error = Some(err.into());
                    self.notify_ui(cx);
                    return;
                }
                let win_size = self.current_window_size_for_preset(Some(w));
                let default_name = p_str::default_new_preset_name(loc);
                match self.app.save_current_as_preset(
                    name,
                    desc,
                    scope,
                    default_name,
                    win_size,
                    Instant::now(),
                ) {
                    Ok(saved) => {
                        self.close_builtin_dialog(w, cx);
                        self.apply_preset_switch_outcome(
                            saved.switched,
                            Some(w),
                            cx,
                            Some(p_str::saved_toast(loc, &saved.saved_name)),
                        );
                    }
                    Err(_) => {
                        self.overlays.dialog_error = Some(self.preset_save_error_message().into());
                        self.notify_ui(cx);
                    }
                }
            }
            BuiltinDialog::PortableConfigImport { candidate, mode } => {
                let was_privacy = self.settings().privacy_mode;
                let wid = self.window_id;
                match self
                    .app
                    .import_portable_profile_from(&candidate, Instant::now(), |files| {
                        // The importer still holds records.lock here.
                        WindowManager::update_import_peers(wid, cx, |app| {
                            app.catalog_mut().retire_imported_edits(files)
                        })
                    }) {
                    Ok((outcome, plugin_out)) => {
                        // After unlock, a background reader may already hold
                        // annotations.lock when the deferred disk refresh runs.
                        if outcome
                            .report
                            .copied_files
                            .contains(&PortableProfileFile::Annotations)
                        {
                            WindowManager::update_import_peers(wid, cx, |app| {
                                app.adopt_imported_annotations(&self.app);
                            });
                        }
                        self.overlays.recording_shortcut = None;
                        self.overlays.shortcut_conflict = None;
                        settings_keys::clear_font_drafts(&mut self.text_inputs);
                        self.dismiss_builtin_dialog_only(w, cx);
                        self.apply_privacy_transition(was_privacy, cx);
                        if !was_privacy && self.settings().privacy_mode {
                            crate::platform::clear_os_recent_documents();
                        }
                        self.apply_workbench_changes(outcome.workbench, Some(w), cx);
                        self.apply_plugin_outcome(plugin_out, Some(w), cx);
                        self.reconcile_plugin_presets(Some(w), cx);
                        if outcome.store_changed {
                            self.sync_favorite_scan_handle();
                            self.clear_history_previews(cx);
                        }
                        self.refresh_portable_import_probe();
                        let sync_stores = outcome.bookmarks_changed || outcome.store_changed;
                        let sync_folder_skips = outcome.folder_skips_changed;
                        cx.defer(move |cx| {
                            if sync_stores {
                                WindowManager::broadcast_store_sync(wid, cx);
                            }
                            if sync_folder_skips {
                                WindowManager::broadcast_folder_skip(wid, cx);
                            }
                        });
                        let active_loc = self.ui_locale();
                        self.show_toast(
                            s_bk::portable_import_success_toast(active_loc, &outcome.report),
                            cx,
                        );
                        self.notify_ui(cx);
                    }
                    Err(err) => {
                        if let PortableImportError::ConfirmationChanged(updated) = &err {
                            // The startup prompt offers a copy into an empty profile.
                            // Switch to the overwrite warning if that profile is no longer fresh.
                            let mode = if updated.target_has_existing_data {
                                PortableImportPromptMode::SettingsManual
                            } else {
                                mode
                            };
                            self.overlays.dialog = Some(BuiltinDialog::PortableConfigImport {
                                mode,
                                candidate: updated.clone(),
                            });
                        }
                        if !err.blocked_targets().is_empty() {
                            WindowManager::sync_workbench(self, cx);
                        }
                        log::warn!("portable config import failed: {err}");
                        self.overlays.dialog_error =
                            Some(s_bk::portable_import_error_message(loc, &err).into());
                        self.notify_ui(cx);
                    }
                }
            }
            BuiltinDialog::EditPreset { id } => {
                let name = self.form_value(dialog_keys::PRESET_NAME).trim().to_string();
                let desc = self.form_value(dialog_keys::PRESET_DESC).trim().to_string();
                if let Some(err) = validate_preset_form(loc, &name, &desc, None) {
                    self.overlays.dialog_error = Some(err.into());
                    self.notify_ui(cx);
                    return;
                }
                match self
                    .app
                    .workbench_mut()
                    .rename_custom_preset(&id, &name, &desc)
                {
                    Ok(true) => {
                        let saved_name = self.app.find_preset(&id).map(|p| p.name).unwrap_or(name);
                        self.close_builtin_dialog(w, cx);
                        self.show_toast(p_str::renamed_toast(loc, &saved_name), cx);
                    }
                    Ok(false) => {
                        self.overlays.dialog_error =
                            Some(p_str::save_preset_failed_error(loc).into());
                        self.notify_ui(cx);
                    }
                    Err(_) => {
                        self.overlays.dialog_error = Some(self.preset_save_error_message().into());
                        self.notify_ui(cx);
                    }
                }
            }
        }
    }
}

/// Title, submit-button label and body of one built-in dialog.
type DialogParts = (&'static str, &'static str, AnyElement);

/// Shared render inputs for the built-in dialog bodies.
struct DialogCx<'a> {
    model: &'a Entity<WindowShell>,
    window: &'a Window,
    cx: &'a App,
    loc: UiLocale,
    t: ThemeTokens,
    on_enter: FormEnterCallback,
}

impl DialogCx<'_> {
    fn input(&self, id: &'static str, key: &'static str, placeholder: &'static str) -> AnyElement {
        render_text_field(
            self.model,
            TextFieldSpec {
                id: id.into(),
                kind: TextFieldKind::Form {
                    key: key.into(),
                    seed: None,
                    secret: false,
                    on_enter: Some(self.on_enter.clone()),
                },
                placeholder: placeholder.into(),
                height: px(30.),
                leading_icon: None,
                borderless: false,
            },
            Some(self.window),
            self.cx,
        )
    }

    fn quick_fill_chips<L: Into<SharedString>, S: Into<String>>(
        &self,
        id_prefix: &'static str,
        field_key: &'static str,
        items: impl IntoIterator<Item = (L, S, bool)>,
    ) -> Div {
        let t = self.t;
        div()
            .w_full()
            .flex()
            .flex_wrap()
            .gap(px(6.))
            .children(
                items
                    .into_iter()
                    .enumerate()
                    .map(|(ix, (label, spec, active))| {
                        let spec = spec.into();
                        chip_button((id_prefix, ix), label, active, t).on_click(model_listener(
                            self.model,
                            move |this, _, w, cx| {
                                this.set_form_value(field_key, spec.clone());
                                this.overlays.dialog_error = None;
                                this.text_inputs.active_form_key = Some(field_key.into());
                                this.text_inputs.focus_active_form(w, cx);
                                this.notify_ui(cx);
                            },
                        ))
                    }),
            )
    }

    fn jump_to_time(&self, cur_pos: f64, duration: f64, cur_val: &str) -> DialogParts {
        let (loc, t) = (self.loc, self.t);
        let inp = self.input(
            "dlg-jump-time",
            dialog_keys::JUMP_TIME,
            loc.pick(
                "例如 01:30、1:02:03、90、45%、+30、-15",
                "e.g. 01:30, 1:02:03, 90, 45%, +30, -15",
            ),
        );
        let trimmed = cur_val.trim();
        let quick_row = self.quick_fill_chips(
            "jump-preset",
            dialog_keys::JUMP_TIME,
            [
                ("-30s", "-30"),
                ("+30s", "+30"),
                ("25%", "25%"),
                ("50%", "50%"),
                ("75%", "75%"),
            ]
            .into_iter()
            .map(|(label, spec)| (label, spec, trimmed == spec)),
        );
        let dur_text = if duration.is_finite() && duration > 0. {
            format_time(duration)
        } else {
            "--:--".into()
        };
        let pos_text = format_time(cur_pos);
        let summary = match loc {
            UiLocale::ZhHans => format!("当前 {pos_text} / 总计 {dur_text}"),
            UiLocale::En => format!("Current {pos_text} / Total {dur_text}"),
        };
        let content = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(note(summary, t.text_sm, t.text_muted).font_family(ThemeFonts::of(self.cx).mono))
            .child(inp)
            .child(quick_row)
            .child(note(
                loc.pick(
                    "支持秒数（90）、分:秒（01:30）、时:分:秒（1:02:03）、百分比（45%）及相对偏移（+30 / -15）",
                    "Supports seconds (90), mm:ss (01:30), hh:mm:ss (1:02:03), percent (45%), and relative offsets (+30 / -15)",
                ),
                t.text_xs,
                t.text_faint,
            ))
            .into_any_element();
        (
            loc.pick("跳转到指定时间", "Jump to Time"),
            loc.pick("跳转", "Jump"),
            content,
        )
    }

    fn edit_time_marker(
        &self,
        id: String,
        position_ms: u64,
        color: Option<ColorLabel>,
    ) -> DialogParts {
        let (loc, t) = (self.loc, self.t);
        let inp = self.input(
            "dlg-marker-label",
            dialog_keys::MARKER_LABEL,
            loc.pick("输入标记备注说明", "Enter marker note"),
        );
        let color_row = div().w_full().flex().flex_wrap().gap(px(4.)).children(
            COLOR_LABELS.iter().copied().enumerate().map(|(ix, opt)| {
                let id = id.clone();
                let name = color_label_opt_name(loc, opt);
                chip_button(("marker-dlg-color", ix), name, color == opt, t).on_click(
                    model_listener(self.model, move |this, _, w, cx| {
                        let cur_label = this.form_value(dialog_keys::MARKER_LABEL).to_owned();
                        this.overlays.dialog = Some(BuiltinDialog::EditTimeMarker {
                            id: id.clone(),
                            position_ms,
                            label: cur_label,
                            color: opt,
                        });
                        this.overlays.dialog_error = None;
                        this.text_inputs.active_form_key = Some(dialog_keys::MARKER_LABEL.into());
                        this.text_inputs.focus_active_form(w, cx);
                        this.notify_ui(cx);
                    }),
                )
            }),
        );
        let ts = format_time(position_ms as f64 / 1000.);
        let ts_line = match loc {
            UiLocale::ZhHans => format!("时间点 {ts}"),
            UiLocale::En => format!("Timestamp {ts}"),
        };
        let content = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(note(ts_line, t.text_sm, t.text_muted).font_family(ThemeFonts::of(self.cx).mono))
            .child(inp)
            .child(note(
                loc.pick("颜色标签", "Color Tag"),
                t.text_xs,
                t.text_dim,
            ))
            .child(color_row)
            .into_any_element();
        (
            loc.pick("编辑时间标记", "Edit Time Marker"),
            loc.pick("保存标记", "Save Marker"),
            content,
        )
    }

    fn open_url(&self) -> DialogParts {
        let (loc, t) = (self.loc, self.t);
        let inp = self.input(
            "dlg-open-url",
            dialog_keys::URL,
            loc.pick(
                "https://example.com/live/stream.m3u8 或 video.mp4",
                "https://example.com/live/stream.m3u8 or video.mp4",
            ),
        );
        let content = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(note(
                loc.pick(
                    "支持 HTTP / HTTPS 视频、HLS (.m3u8)、音频与远程图片直链",
                    "Supports HTTP/HTTPS video, HLS (.m3u8), audio, and direct remote image URLs",
                ),
                t.text_sm,
                t.text_dim,
            ))
            .child(inp)
            .child(super::plugin_runtime::sources::render_url_resolver_choice(
                self.model, self.cx,
            ))
            .into_any_element();
        (
            super::strings::chrome::open_stream_dialog_title(loc),
            loc.pick("打开播放", "Open"),
            content,
        )
    }

    fn install_github_plugin(&self, cur_val: &str) -> DialogParts {
        let (loc, t) = (self.loc, self.t);
        let inp = self.input(
            "dlg-gh-plugin-spec",
            dialog_keys::GITHUB_PLUGIN_SPEC,
            loc.pick(
                "iris-plugins/iris-plugin-bilibili 或 github:owner/repo#v0.0.2",
                "iris-plugins/iris-plugin-bilibili or github:owner/repo#v0.0.2",
            ),
        );
        let m = self.model.read(self.cx);
        let prefer_en = loc == UiLocale::En;
        let quick_specs: Vec<(String, String)> =
            match m.plugins().plugin_directory().registry.as_ref() {
                Some(reg) if !reg.entries.is_empty() => reg
                    .entries
                    .iter()
                    .take(4)
                    .map(|entry| {
                        (
                            entry.display_name(prefer_en).to_owned(),
                            entry.github_spec.clone(),
                        )
                    })
                    .collect(),
                _ => vec![
                    (
                        "Bilibili".into(),
                        "iris-plugins/iris-plugin-bilibili".into(),
                    ),
                    (
                        loc.pick("红果短剧", "Hongguo Drama").into(),
                        "iris-plugins/iris-plugin-hongguo".into(),
                    ),
                ],
            };
        let trimmed = cur_val.trim();
        let quick_row = self.quick_fill_chips(
            "gh-preset",
            dialog_keys::GITHUB_PLUGIN_SPEC,
            quick_specs.into_iter().map(|(label, spec)| {
                let active = trimmed.eq_ignore_ascii_case(&spec);
                (format!("{label} ({spec})"), spec, active)
            }),
        );
        let content = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(note(
                loc.pick(
                    "支持 npm 风格简写（owner/repo、github:owner/repo）、#tag 或 @tag 版本锁定，以及完整 GitHub 仓库/Release 链接。",
                    "Supports owner/repo, github:owner/repo, #tag/@tag version pins, or full GitHub repo/release URLs.",
                ),
                t.text_sm,
                t.text_dim,
            ))
            .child(inp)
            .child(note(
                loc.pick("常用社区插件快捷填入：", "Popular community plugins:"),
                t.text_xs,
                t.text_faint,
            ))
            .child(quick_row)
            .child(note(
                loc.pick(
                    "将从仓库 GitHub Releases 下载预编译 .irisplugin 并强校验 SHA-256，首次安装需确认权限；未锁版本时后续自动更新并保留登录态。",
                    "Downloads prebuilt .irisplugin from GitHub Releases with SHA-256 verification and permission review; unpinned installs auto-update while keeping credentials.",
                ),
                t.text_xs,
                t.text_faint,
            ))
            .into_any_element();
        (
            loc.pick("从 GitHub 安装插件", "Install Plugin from GitHub"),
            loc.pick("拉取并审核", "Fetch & Review"),
            content,
        )
    }

    fn confirm_uninstall(
        &self,
        plugin_id: String,
        plugin_name: String,
        keep_data: bool,
    ) -> DialogParts {
        let (loc, t) = (self.loc, self.t);
        let m = self.model.read(self.cx);
        let warnings = m
            .plugins()
            .list()
            .iter()
            .find(|info| info.id == plugin_id)
            .map(|info| super::settings::dependency_warnings(m, info, t))
            .unwrap_or_default();
        let pid_toggle = plugin_id.clone();
        let desc = if keep_data {
            loc.pick(
                "将立即停止并移除该插件包；登录凭据与偏好设置将保留在本地，重新安装插件包时可由你选择是否恢复。",
                "Stops and removes the plugin package while keeping credentials and preferences locally for future reinstall.",
            )
        } else {
            loc.pick(
                "将立即停止该插件并彻底清除其安装包、登录凭据、本地状态与网络授权记录。",
                "Stops the plugin and permanently removes its package, credentials, local state, and network grants.",
            )
        };
        let prompt = match loc {
            UiLocale::ZhHans => format!("确定要删除插件「{plugin_name}」吗？"),
            UiLocale::En => format!("Remove plugin \"{plugin_name}\"?"),
        };
        let content = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(note(prompt, t.text_md, t.text))
            .child(
                note(plugin_id, t.text_sm, t.text_muted).font_family(ThemeFonts::of(self.cx).mono),
            )
            .children(warnings)
            .child(checkbox(
                "uninstall-keep-data",
                keep_data,
                loc.pick(
                    "保留登录凭据与偏好设置（供后续重装恢复）",
                    "Keep credentials and preferences for future reinstall",
                ),
                t,
                None,
                model_listener(self.model, move |this, &next, _, cx| {
                    if let Some(BuiltinDialog::ConfirmUninstallPlugin {
                        plugin_id,
                        keep_data,
                        ..
                    }) = &mut this.overlays.dialog
                        && *plugin_id == pid_toggle
                    {
                        *keep_data = next;
                        this.notify_ui(cx);
                    }
                }),
            ))
            .child(note(desc, t.text_sm, t.text_dim))
            .into_any_element();
        (
            loc.pick("删除插件", "Remove Plugin"),
            loc.pick("确认删除", "Remove"),
            content,
        )
    }

    fn save_preset(
        &self,
        scope: PresetCaptureScope,
        cur_win_size: Option<(f32, f32)>,
    ) -> DialogParts {
        let (loc, t) = (self.loc, self.t);
        let name_inp = self.input(
            "dlg-preset-name",
            dialog_keys::PRESET_NAME,
            p_str::name_placeholder(loc),
        );
        let desc_inp = self.input(
            "dlg-preset-desc",
            dialog_keys::PRESET_DESC,
            p_str::desc_placeholder(loc),
        );
        let update_scope = |field: fn(&mut PresetCaptureScope) -> &mut bool| {
            model_listener(self.model, move |this, &next, _, cx| {
                if set_capture_option(this.overlays.dialog.as_mut(), field, next) {
                    this.overlays.dialog_error = None;
                    this.notify_ui(cx);
                }
            })
        };
        let content = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(note(p_str::name_label(loc), t.text_xs, t.text_dim))
            .child(name_inp)
            .child(note(p_str::desc_label(loc), t.text_xs, t.text_dim))
            .child(desc_inp)
            .child(note(p_str::scope_heading(loc), t.text_xs, t.text_dim).pt(px(2.)))
            .child(checkbox(
                "preset-scope-layout",
                scope.layout,
                p_str::scope_layout_label(loc),
                t,
                None,
                update_scope(|s| &mut s.layout),
            ))
            .child(checkbox(
                "preset-scope-window-size",
                scope.window_size,
                p_str::scope_window_size_label(loc, cur_win_size),
                t,
                None,
                update_scope(|s| &mut s.window_size),
            ))
            .child(checkbox(
                "preset-scope-playback",
                scope.playback,
                p_str::scope_playback_label(loc),
                t,
                None,
                update_scope(|s| &mut s.playback),
            ))
            .child(checkbox(
                "preset-scope-plugins",
                scope.plugins,
                p_str::scope_plugins_label(loc),
                t,
                None,
                update_scope(|s| &mut s.plugins),
            ))
            .into_any_element();
        (
            p_str::save_dialog_title(loc),
            p_str::save_dialog_submit(loc),
            content,
        )
    }

    fn edit_preset(&self) -> DialogParts {
        let (loc, t) = (self.loc, self.t);
        let name_inp = self.input(
            "dlg-preset-name",
            dialog_keys::PRESET_NAME,
            p_str::name_placeholder(loc),
        );
        let desc_inp = self.input(
            "dlg-preset-desc",
            dialog_keys::PRESET_DESC,
            p_str::desc_placeholder(loc),
        );
        let content = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(note(p_str::name_label(loc), t.text_xs, t.text_dim))
            .child(name_inp)
            .child(note(p_str::desc_label(loc), t.text_xs, t.text_dim))
            .child(desc_inp)
            .into_any_element();
        (
            p_str::edit_dialog_title(loc),
            p_str::edit_dialog_submit(loc),
            content,
        )
    }

    fn portable_config_import(
        &self,
        mode: PortableImportPromptMode,
        candidate: &PortableImportCandidate,
    ) -> (&'static str, &'static str, &'static str, AnyElement) {
        let (loc, t) = (self.loc, self.t);
        let mono = ThemeFonts::of(self.cx).mono;
        let is_startup = mode == PortableImportPromptMode::Startup;
        let warn_overwrite = !is_startup && candidate.target_has_existing_data;
        let lead = if is_startup {
            s_bk::portable_import_startup_lead(loc)
        } else {
            s_bk::portable_import_manual_lead(loc)
        };
        let badges =
            hstack(6.)
                .w_full()
                .flex_wrap()
                .children(candidate.available_files.iter().map(|&file| {
                    badge_pill(
                        s_bk::portable_profile_file_label(loc, file),
                        false,
                        t,
                        self.cx,
                    )
                }));
        let content = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(note(lead, t.text_md, t.text))
            .child(note(
                s_bk::portable_import_items_label(loc),
                t.text_xs,
                t.text_dim,
            ))
            .child(badges)
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(note(
                        s_bk::portable_import_source_label(loc),
                        t.text_xs,
                        t.text_dim,
                    ))
                    .child(
                        hstack(0.).w_full().child(
                            ellipsis_text(candidate.source_dir.display().to_string())
                                .flex_1()
                                .font_family(mono)
                                .text_size(t.text_xs)
                                .text_color(t.text_faint),
                        ),
                    ),
            )
            .when(warn_overwrite, |d| {
                d.child(note(
                    s_bk::portable_import_manual_overwrite_warning(loc),
                    t.text_sm,
                    t.danger,
                ))
            })
            .child(note(
                s_bk::portable_import_copy_safety_note(loc),
                t.text_xs,
                t.text_muted,
            ))
            .when(is_startup, |d| {
                d.child(note(
                    s_bk::portable_import_startup_later_hint(loc),
                    t.text_xs,
                    t.text_faint,
                ))
            })
            .into_any_element();
        let (title, cancel_label, submit_label) = match mode {
            PortableImportPromptMode::Startup => (
                s_bk::portable_import_startup_title(loc),
                s_bk::portable_import_decline_fresh(loc),
                s_bk::portable_import_submit_copy(loc),
            ),
            PortableImportPromptMode::SettingsManual => (
                s_bk::portable_import_manual_title(loc),
                loc.pick("取消", "Cancel"),
                if candidate.target_has_existing_data {
                    s_bk::portable_import_manual_overwrite_submit(loc)
                } else {
                    s_bk::portable_import_manual_submit(loc)
                },
            ),
        };
        (title, cancel_label, submit_label, content)
    }
}

// Change only the requested field. Another checkbox may have been activated
// since this row was rendered, or the dialog may already have closed.
fn set_capture_option(
    dialog: Option<&mut BuiltinDialog>,
    field: fn(&mut PresetCaptureScope) -> &mut bool,
    next: bool,
) -> bool {
    let Some(BuiltinDialog::SavePreset { scope }) = dialog else {
        return false;
    };
    let value = field(scope);
    if *value == next {
        return false;
    }
    *value = next;
    true
}

fn validate_preset_form(
    loc: UiLocale,
    name: &str,
    desc: &str,
    scope: Option<PresetCaptureScope>,
) -> Option<&'static str> {
    if name.is_empty() {
        return Some(p_str::name_empty_error(loc));
    }
    if name.len() > 64 {
        return Some(p_str::name_too_long_error(loc));
    }
    if desc.len() > 160 {
        return Some(p_str::desc_too_long_error(loc));
    }
    if iris_core::text::has_control_or_bidi(name) || iris_core::text::has_control_or_bidi(desc) {
        return Some(p_str::text_control_error(loc));
    }
    if let Some(sc) = scope
        && !sc.layout
        && !sc.window_size
        && !sc.playback
        && !sc.plugins
    {
        return Some(p_str::scope_empty_error(loc));
    }
    None
}

/// One line of dialog copy at the given size and colour.
fn note(text: impl Into<SharedString>, size: Pixels, color: Rgba) -> Div {
    div().text_size(size).text_color(color).child(text.into())
}

pub(super) fn render_builtin_dialog(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let dialog = m.builtin_dialog_for(window)?.clone();
    let dialog_error = m.overlays.dialog_error.clone();
    let t = ThemeTokens::of(cx);
    let vp = window.viewport_size();
    let scrim_top_px = if m.overlays.dialog_in_settings {
        px(0.)
    } else {
        m.modal_scrim_top(t)
    };
    let scrim_top = f32::from(scrim_top_px);
    let scale = t.ui_scale.max(1.0);
    let modal_w = (f32::from(vp.width) - 32.).clamp(0., (460. * scale).round());
    let max_h = (f32::from(vp.height) - scrim_top - 32.).clamp(0., (520. * scale).round());

    let cancel_cb: ModalCallback<WindowShell> = Rc::new(WindowShell::close_builtin_dialog);
    let submit_cb: ModalCallback<WindowShell> =
        if matches!(dialog, BuiltinDialog::PortableConfigImport { .. }) {
            // Two clicks can reach the old button before the updated confirmation paints.
            let displayed = dialog.clone();
            Rc::new(move |this, w, cx| {
                if this.overlays.dialog.as_ref() == Some(&displayed) {
                    this.submit_builtin_dialog(w, cx);
                }
            })
        } else {
            Rc::new(WindowShell::submit_builtin_dialog)
        };

    let dcx = DialogCx {
        model,
        window,
        cx,
        loc,
        t,
        on_enter: submit_cb.clone(),
    };
    let (cur_pos, cur_dur) = {
        let st = m.playback_view().state();
        (st.time_pos, st.duration)
    };
    let is_danger = match &dialog {
        BuiltinDialog::ConfirmUninstallPlugin { .. } => true,
        BuiltinDialog::PortableConfigImport {
            mode: PortableImportPromptMode::SettingsManual,
            candidate,
        } => candidate.target_has_existing_data,
        _ => false,
    };
    let scroll_key: SharedString = match &dialog {
        BuiltinDialog::OpenUrl => "open-url".into(),
        BuiltinDialog::JumpToTime => "jump-to-time".into(),
        BuiltinDialog::EditTimeMarker { id, .. } => format!("edit-marker:{id}").into(),
        BuiltinDialog::InstallGithubPlugin => "install-github-plugin".into(),
        BuiltinDialog::ConfirmUninstallPlugin { plugin_id, .. } => {
            format!("confirm-uninstall:{plugin_id}").into()
        }
        BuiltinDialog::SavePreset { .. } => "save-preset".into(),
        BuiltinDialog::EditPreset { id } => format!("edit-preset:{id}").into(),
        BuiltinDialog::PortableConfigImport { mode, .. } => {
            format!("portable-import:{mode:?}").into()
        }
    };
    let cur_win_size = m.current_window_size_for_preset(Some(window));
    let default_cancel = loc.pick("取消", "Cancel");
    let (title, cancel_label, submit_label, body) = match dialog {
        BuiltinDialog::OpenUrl => {
            let (title, submit, body) = dcx.open_url();
            (title, default_cancel, submit, body)
        }
        BuiltinDialog::JumpToTime => {
            let (title, submit, body) =
                dcx.jump_to_time(cur_pos, cur_dur, m.form_value(dialog_keys::JUMP_TIME));
            (title, default_cancel, submit, body)
        }
        BuiltinDialog::EditTimeMarker {
            id,
            position_ms,
            color,
            ..
        } => {
            let (title, submit, body) = dcx.edit_time_marker(id, position_ms, color);
            (title, default_cancel, submit, body)
        }
        BuiltinDialog::InstallGithubPlugin => {
            let (title, submit, body) =
                dcx.install_github_plugin(m.form_value(dialog_keys::GITHUB_PLUGIN_SPEC));
            (title, default_cancel, submit, body)
        }
        BuiltinDialog::ConfirmUninstallPlugin {
            plugin_id,
            plugin_name,
            keep_data,
        } => {
            let (title, submit, body) = dcx.confirm_uninstall(plugin_id, plugin_name, keep_data);
            (title, default_cancel, submit, body)
        }
        BuiltinDialog::SavePreset { scope } => {
            let (title, submit, body) = dcx.save_preset(scope, cur_win_size);
            (title, default_cancel, submit, body)
        }
        BuiltinDialog::EditPreset { .. } => {
            let (title, submit, body) = dcx.edit_preset();
            (title, default_cancel, submit, body)
        }
        BuiltinDialog::PortableConfigImport { mode, candidate } => {
            dcx.portable_config_import(mode, &candidate)
        }
    };

    let spec = ModalShellSpec::dialog(
        "builtin-dialog",
        title,
        scrim_top_px,
        modal_w,
        max_h,
        cancel_label,
        submit_label,
        body,
        cancel_cb,
        submit_cb,
    )
    .with_body_scroll_key(scroll_key)
    .with_submit_danger(is_danger)
    .with_error(dialog_error);
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let spec = spec.with_footer_probes(Default::default(), m.chrome.probes.dialog_submit.clone());
    Some(modal_shell(model, spec, t, cx))
}

#[cfg(test)]
mod tests {
    use super::{BuiltinDialog, PresetCaptureScope, set_capture_option};

    #[test]
    fn preset_choices_from_the_same_frame_update_only_their_own_field() {
        let displayed = PresetCaptureScope::default();
        let mut dialog = BuiltinDialog::SavePreset { scope: displayed };
        let set_window_size: fn(&mut PresetCaptureScope) -> &mut bool = |s| &mut s.window_size;
        assert!(set_capture_option(
            Some(&mut dialog),
            |s| &mut s.layout,
            !displayed.layout,
        ));
        assert!(set_capture_option(
            Some(&mut dialog),
            set_window_size,
            !displayed.window_size,
        ));
        assert!(!set_capture_option(
            Some(&mut dialog),
            set_window_size,
            !displayed.window_size,
        ));
        let BuiltinDialog::SavePreset { scope } = dialog else {
            panic!("preset dialog was replaced");
        };
        assert_eq!(
            scope,
            PresetCaptureScope {
                layout: !displayed.layout,
                window_size: !displayed.window_size,
                ..displayed
            }
        );
    }

    #[test]
    fn stale_preset_request_cannot_reopen_or_replace_a_dialog() {
        let mut dialog = BuiltinDialog::OpenUrl;
        assert!(!set_capture_option(None, |s| &mut s.plugins, false));
        assert!(!set_capture_option(
            Some(&mut dialog),
            |s| &mut s.playback,
            false
        ));
        assert!(matches!(dialog, BuiltinDialog::OpenUrl));
    }

    #[test]
    fn portable_config_import_dialog_has_no_text_input_and_distinct_modes() {
        use std::path::PathBuf;

        use iris_core::portable_import::{PortableImportCandidate, PortableProfileFile};

        use super::PortableImportPromptMode;

        let candidate = PortableImportCandidate {
            source_dir: PathBuf::from("/standard/Iris"),
            target_dir: PathBuf::from("/usb/portable_data"),
            available_files: vec![PortableProfileFile::Settings, PortableProfileFile::Keymap],
            target_has_existing_data: false,
        };
        let startup = BuiltinDialog::PortableConfigImport {
            mode: PortableImportPromptMode::Startup,
            candidate: candidate.clone(),
        };
        let manual = BuiltinDialog::PortableConfigImport {
            mode: PortableImportPromptMode::SettingsManual,
            candidate,
        };
        assert!(!startup.has_input("url"));
        assert!(!manual.has_input("url"));
        assert_ne!(startup, manual);
    }
}
