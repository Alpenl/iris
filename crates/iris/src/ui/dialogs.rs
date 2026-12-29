//! Built-in input and confirmation dialogs, plus Tab cycling across modal fields.

use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_core::library::Kind;
use iris_core::locale::UiLocale;
use iris_core::player::{format_time, parse_jump_timestamp};
use iris_core::portable_import::{
    PortableImportCandidate, PortableImportDecision, PortableImportError, PortableProfileFile,
    record_portable_import_decision_in,
};
use iris_core::preset::PresetCaptureScope;
use iris_core::store::{AnnotationEdit, ColorLabel, TimeMarker};

use super::WindowShell;
use super::kit::form::toggle;
use super::kit::modal::{ModalCallback, ModalShellSpec, modal_shell};
use super::kit::text_field::{
    FormEnterCallback, TextFieldKind, TextFieldSpec, TextInputState, render_text_field,
};
use super::kit::{Button, ellipsis_text, hstack, text_label, tip_in, vstack};
use super::plugin_runtime::annotations::{COLOR_LABELS, color_label_opt_name, label_swatch};
use super::state::{
    BuiltinDialog, PluginInstallTarget, PortableImportPromptMode, dialog_keys, settings_keys,
};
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
        self.cancel_player_inline_form(Some(window), cx);
        self.begin_overlay_focus(window, cx);
        let initial_field = match &dialog {
            BuiltinDialog::OpenUrl => {
                self.set_form_value(dialog_keys::URL, "");
                self.set_form_value(dialog_keys::URL_RESOLVER, "auto");
                Some(dialog_keys::URL)
            }
            BuiltinDialog::JumpToTime => {
                self.set_form_value(dialog_keys::JUMP_TIME, "");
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
            BuiltinDialog::DownloadingGithubPlugin(_)
            | BuiltinDialog::ConfirmUninstallPlugin { .. }
            | BuiltinDialog::PortableConfigImport { .. } => None,
            BuiltinDialog::SavePreset { .. } => {
                self.set_form_value(dialog_keys::PRESET_NAME, "");
                self.text_inputs
                    .form_fields
                    .remove(dialog_keys::PRESET_DESC);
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
            self.text_inputs.focus_form(key.into(), window, cx);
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

    pub(super) fn close_builtin_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        let owns_dialog = if self.overlays.dialog_in_settings {
            self.is_settings_window(window)
        } else {
            self.is_player_window(window)
        };
        self.overlays.dialog.as_ref().filter(|_| owns_dialog)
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
        } else if let Some(dialog) = self.builtin_dialog_for(window) {
            match dialog {
                BuiltinDialog::EditPreset { .. } => vec![
                    (dialog_keys::PRESET_NAME.into(), None),
                    (dialog_keys::PRESET_DESC.into(), None),
                ],
                _ => dialog_input_key(dialog)
                    .into_iter()
                    .map(|key| (key.into(), None))
                    .collect(),
            }
        } else if settings {
            if !self.is_form_key_visible(settings_keys::UI_FONT)
                || self.text_inputs.active_form_key() == Some(settings_keys::GLOBAL_SEARCH)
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
            && let Some(key) = self.text_inputs.active_form_key()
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
            .active_form_key()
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
        self.text_inputs.focus_form(key.clone(), window, cx);
        if let Some(ix) = *scroll_ix {
            self.text_inputs.modal_scroll.scroll_to_item(ix);
        }
        self.notify_ui(cx);
    }

    fn can_jump_now(&self) -> bool {
        let view = self.playback_view();
        let state = view.state();
        matches!(view.kind(), Some(Kind::Video | Kind::Audio))
            && view.is_loaded()
            && seekable_duration(state.is_live, state.duration)
    }

    // Rendering and every path to Enter use the same current draft and media.
    fn submit_block(&self, dialog: &BuiltinDialog) -> Option<SubmitBlock> {
        let loc = self.ui_locale();
        if self.prompt_covers_forms() {
            return Some(SubmitBlock::Hint(loc.pick(
                "请先处理播放器中的确认提示",
                "Finish the confirmation in the player first",
            )));
        }
        if self.text_inputs.active_form_key().is_some_and(|key| {
            dialog.has_input(key)
                && self
                    .text_inputs
                    .form_fields
                    .get(key)
                    .is_some_and(|field| field.marked_range.is_some())
        }) {
            return Some(SubmitBlock::Hint(
                loc.pick("请先确认输入", "Finish composing text first"),
            ));
        }
        match dialog {
            BuiltinDialog::JumpToTime if !self.can_jump_now() => Some(SubmitBlock::Error(
                super::strings::feedback::cannot_seek(loc),
            )),
            BuiltinDialog::SavePreset { .. } | BuiltinDialog::EditPreset { .. }
                if self.app.workbench().is_presets_write_blocked() =>
            {
                Some(SubmitBlock::Error(p_str::write_blocked_error(loc)))
            }
            BuiltinDialog::SavePreset { scope } if !has_capture_scope(*scope) => {
                Some(SubmitBlock::Error(p_str::scope_empty_error(loc)))
            }
            BuiltinDialog::DownloadingGithubPlugin(_) => Some(SubmitBlock::Busy),
            _ => empty_input_reason(dialog, loc, self.form_value(dialog_input_key(dialog)?))
                .map(SubmitBlock::Hint),
        }
    }

    pub(super) fn finish_github_dialog(&mut self) -> bool {
        let Some(BuiltinDialog::DownloadingGithubPlugin(request)) = &self.overlays.dialog else {
            return false;
        };
        match request.result() {
            None => false,
            Some(Ok(id))
                if self
                    .plugins()
                    .review_summary()
                    .is_some_and(|review| review.id == id) =>
            {
                // close_all_overlays deliberately leaves Settings dialogs alone.
                // This receipt, and only this receipt, hands off to player consent.
                self.overlays.close_dialog(&mut self.text_inputs)
            }
            Some(result) => {
                self.overlays.dialog = Some(BuiltinDialog::InstallGithubPlugin);
                let error = result.err().unwrap_or_else(|| {
                    self.ui_locale()
                        .pick("审核已失效，请重试", "Review expired. Try again.")
                        .into()
                });
                self.overlays.dialog_error = Some(error.into());
                true
            }
        }
    }

    pub(super) fn submit_builtin_dialog(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.builtin_dialog_for(w).cloned() else {
            return;
        };
        if self.submit_block(&dialog).is_some() {
            return;
        }
        let loc = self.ui_locale();
        match dialog {
            BuiltinDialog::OpenUrl => {
                let url = self.form_value(dialog_keys::URL).trim().to_owned();
                let resolver = self.url_dialog_resolver().to_owned();
                if matches!(
                    iris_app::parse_direct_stream_input(loc, &url, None),
                    iris_app::DirectStreamTarget::InvalidScheme
                ) {
                    self.overlays.dialog_error = Some(
                        loc.pick(
                            "只能打开 http 或 https 开头的网址",
                            "Enter a valid HTTP or HTTPS URL",
                        )
                        .into(),
                    );
                    self.notify_ui(cx);
                    return;
                }
                if self.window_occupancy().is_protected() {
                    let wid = self.window_id;
                    cx.defer(move |cx| {
                        WindowManager::route_open_user_url_from_window(
                            wid,
                            iris_app::OpenOrigin::InAppExplicit,
                            url,
                            resolver,
                            cx,
                        );
                    });
                } else if !self.open_user_url(&url, &resolver, cx) {
                    return;
                }
                self.close_builtin_dialog(w, cx);
            }
            BuiltinDialog::JumpToTime => {
                let raw = self.form_value(dialog_keys::JUMP_TIME).trim();
                let st = self.playback_view().state();
                let target = match jump_target(loc, raw, st.time_pos, st.duration) {
                    Ok(target) => target,
                    Err(error) => {
                        self.overlays.dialog_error = Some(error.into());
                        self.notify_ui(cx);
                        return;
                    }
                };
                self.close_builtin_dialog(w, cx);
                let out = self.app.seek_absolute(target);
                let ok = out.error.is_none();
                self.apply_playback_action(out, cx);
                if ok {
                    self.show_osd(format_time(target), cx);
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
                            "太长了，最多 256 字节（约 85 个汉字）",
                            "Use up to 256 UTF-8 bytes for the note",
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
                match self.app.plugins_mut().install_github_dialog(&spec) {
                    Ok(request) => {
                        self.overlays.dialog_error = None;
                        self.overlays.dialog =
                            Some(BuiltinDialog::DownloadingGithubPlugin(request));
                        self.blur_modal_form_focus(w, cx);
                        cx.defer(move |cx| WindowManager::broadcast_github_mirror(wid, cx));
                    }
                    Err(err) => self.overlays.dialog_error = Some(err.into()),
                }
                self.notify_ui(cx);
            }
            BuiltinDialog::DownloadingGithubPlugin(_) => {}
            BuiltinDialog::ConfirmUninstallPlugin {
                target, keep_data, ..
            } => {
                self.close_builtin_dialog(w, cx);
                if target.current(self.plugins().list()).is_some() {
                    self.uninstall_plugin(&target.plugin_id, keep_data, cx);
                } else {
                    self.show_error_toast(
                        iris_app::error_code_label(loc, iris_api::v2::ErrorCode::StaleHandle)
                            .to_owned(),
                        cx,
                    );
                }
            }
            BuiltinDialog::SavePreset { scope } => {
                let name = self.form_value(dialog_keys::PRESET_NAME).trim().to_string();
                if let Some(err) = validate_preset_form(loc, &name, "") {
                    self.overlays.dialog_error = Some(err.into());
                    self.notify_ui(cx);
                    return;
                }
                self.request_preset_change(
                    iris_app::PresetSwitchRequest::Save {
                        name,
                        description: String::new(),
                        scope,
                    },
                    Some(w),
                    cx,
                );
            }
            BuiltinDialog::PortableConfigImport { candidate, mode } => {
                let was_privacy = self.settings().privacy_mode;
                let wid = self.window_id;
                match self.with_font_sync(|app| {
                    app.import_portable_profile_from(&candidate, Instant::now(), |files| {
                        // The importer still holds records.lock here.
                        WindowManager::update_import_peers(wid, cx, |app| {
                            app.catalog_mut().retire_imported_edits(files)
                        })
                    })
                }) {
                    Ok((outcome, plugin_out)) => {
                        WindowManager::profile_imports(cx).saved(&outcome.report.copied_files);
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
                        self.overlays
                            .finish_profile_import(&mut self.text_inputs, outcome.settings_changed);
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
                        let report = &outcome.report;
                        let message = if report.skipped_symlinks.is_empty() {
                            let copied = s_bk::portable_profile_file_summary(
                                active_loc,
                                &report.copied_files,
                            );
                            match active_loc {
                                UiLocale::ZhHans => format!("已带入{copied}"),
                                UiLocale::En => format!("Imported {copied}"),
                            }
                        } else {
                            s_bk::portable_import_success_toast(active_loc, report)
                        };
                        self.show_toast(message, cx);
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
                        self.overlays.dialog_error = Some(portable_error(loc, &err).into());
                        self.notify_ui(cx);
                    }
                }
            }
            BuiltinDialog::EditPreset { id } => {
                let name = self.form_value(dialog_keys::PRESET_NAME).trim().to_string();
                let desc = self.form_value(dialog_keys::PRESET_DESC).trim().to_string();
                if let Some(err) = validate_preset_form(loc, &name, &desc) {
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
                        WindowManager::profile_imports(cx).saved(&[PortableProfileFile::Presets]);
                        WindowManager::sync_workbench(self, cx);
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

#[derive(Clone, Copy)]
enum SubmitBlock {
    Hint(&'static str),
    Error(&'static str),
    Busy,
}

fn seekable_duration(is_live: bool, duration: f64) -> bool {
    !is_live && duration.is_finite() && duration > 0.
}

fn jump_target(loc: UiLocale, raw: &str, current: f64, duration: f64) -> Result<f64, String> {
    parse_jump_timestamp(raw, current, duration).ok_or_else(|| {
        // Let the core parser distinguish a valid absolute time past the end
        // from a syntax error without duplicating its clock grammar.
        if parse_jump_timestamp(raw, current, f64::MAX).is_some_and(|time| time > duration) {
            let end = format_time(duration);
            match loc {
                UiLocale::ZhHans => format!("超过了总时长 {end}"),
                UiLocale::En => format!("That’s past the total duration of {end}"),
            }
        } else {
            loc.pick(
                "写成 12:30、45% 或 +30",
                "Use a time like 12:30, 45% or +30",
            )
            .into()
        }
    })
}

fn dialog_input_key(dialog: &BuiltinDialog) -> Option<&'static str> {
    match dialog {
        BuiltinDialog::OpenUrl => Some(dialog_keys::URL),
        BuiltinDialog::JumpToTime => Some(dialog_keys::JUMP_TIME),
        BuiltinDialog::EditTimeMarker { .. } => Some(dialog_keys::MARKER_LABEL),
        BuiltinDialog::InstallGithubPlugin => Some(dialog_keys::GITHUB_PLUGIN_SPEC),
        BuiltinDialog::SavePreset { .. } | BuiltinDialog::EditPreset { .. } => {
            Some(dialog_keys::PRESET_NAME)
        }
        _ => None,
    }
}

fn empty_input_reason(dialog: &BuiltinDialog, loc: UiLocale, value: &str) -> Option<&'static str> {
    if !value.trim().is_empty() {
        return None;
    }
    match dialog {
        BuiltinDialog::OpenUrl => Some(loc.pick("请输入网址", "Enter a URL")),
        BuiltinDialog::JumpToTime => Some(loc.pick("请输入时间", "Enter a time")),
        BuiltinDialog::InstallGithubPlugin => {
            Some(loc.pick("请输入仓库名或网址", "Enter a repository or URL"))
        }
        BuiltinDialog::SavePreset { .. } | BuiltinDialog::EditPreset { .. } => {
            Some(p_str::name_empty_error(loc))
        }
        _ => None,
    }
}

/// Title, submit-button label and body of one built-in dialog.
type DialogParts = (SharedString, &'static str, AnyElement);

/// Shared render inputs for the built-in dialog bodies.
struct DialogCx<'a> {
    model: &'a Entity<WindowShell>,
    window: &'a Window,
    cx: &'a App,
    loc: UiLocale,
    t: ThemeTokens,
    on_enter: FormEnterCallback,
    error: Option<SharedString>,
}

impl DialogCx<'_> {
    fn input(
        &self,
        id: &'static str,
        key: &'static str,
        label: &'static str,
        placeholder: impl Into<SharedString>,
    ) -> AnyElement {
        let placeholder = placeholder.into();
        div()
            .id(super::kit::stable_element_id("dialog-field", id))
            .role(gpui::Role::TextInput)
            .aria_label(label)
            .aria_description(placeholder.clone())
            .aria_value(self.model.read(self.cx).form_value(key).to_owned())
            .w_full()
            .min_w(px(0.))
            .child(render_text_field(
                self.model,
                TextFieldSpec {
                    id: id.into(),
                    kind: TextFieldKind::Form {
                        key: key.into(),
                        seed: None,
                        secret: false,
                        on_enter: Some(self.on_enter.clone()),
                    },
                    placeholder,
                    height: self.t.control_h_md,
                    leading_icon: None,
                    borderless: false,
                },
                Some(self.window),
                self.cx,
            ))
            .into_any_element()
    }

    fn feedback(&self, hint: Option<&'static str>) -> Option<AnyElement> {
        let t = self.t;
        if let Some(error) = &self.error {
            return Some(
                hstack(8.)
                    .id("dialog-error")
                    .w_full()
                    .role(gpui::Role::Alert)
                    .aria_label(error.clone())
                    .child(div().flex_none().size(px(6.)).bg(t.danger))
                    .child(
                        text_label(error.clone(), t.text_sm, t.danger)
                            .flex_1()
                            .min_w(px(0.)),
                    )
                    .into_any_element(),
            );
        }
        hint.map(|text| text_label(text, t.text_sm, t.text_dim).into_any_element())
    }

    fn jump_to_time(&self, cur_pos: f64, duration: f64) -> DialogParts {
        let (loc, t) = (self.loc, self.t);
        let inp = self.input(
            "dlg-jump-time",
            dialog_keys::JUMP_TIME,
            loc.pick("跳转到", "Jump to"),
            format_time(cur_pos),
        );
        let content = vstack(10.)
            .w_full()
            .child(
                hstack(8.)
                    .w_full()
                    .child(div().flex_1().min_w(px(0.)).child(inp))
                    .child(
                        text_label(
                            format!("/ {}", format_time(duration)),
                            t.text_sm,
                            t.text_dim,
                        )
                        .flex_none()
                        .font_family(ThemeFonts::of(self.cx).mono),
                    ),
            )
            .children(self.feedback(Some(loc.pick(
                "也可以写 45%、+30 或 -15",
                "You can also enter 45%, +30 or -15",
            ))))
            .into_any_element();
        (
            loc.pick("跳转到", "Jump to").into(),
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
            loc.pick("标记说明", "Marker note"),
            loc.pick("写点什么", "Add a note"),
        );
        let color_row =
            hstack(4.)
                .w_full()
                .flex_wrap()
                .children(COLOR_LABELS.iter().copied().enumerate().map(|(ix, opt)| {
                    let id = id.clone();
                    let name = color_label_opt_name(loc, opt);
                    Button::ghost(("marker-dlg-color", ix), t)
                        .aria_label(name)
                        .tooltip(tip_in(t, name, None))
                        .selected(color == opt)
                        .when(color == opt, |button| {
                            button.border_1().border_color(t.text)
                        })
                        .child(
                            div()
                                .size(px(16.))
                                .border_1()
                                .bg(opt.map(label_swatch).unwrap_or(t.panel))
                                .border_color(opt.map(label_swatch).unwrap_or(t.line_strong)),
                        )
                        .stop_mouse_down(MouseButton::Left)
                        .on_click(model_listener(self.model, move |this, _, w, cx| {
                            if let Some(BuiltinDialog::EditTimeMarker {
                                id: active, color, ..
                            }) = &mut this.overlays.dialog
                                && *active == id
                            {
                                *color = opt;
                                this.text_inputs.focus_form(
                                    dialog_keys::MARKER_LABEL.into(),
                                    w,
                                    cx,
                                );
                                this.notify_ui(cx);
                            }
                        }))
                }));
        let ts = format_time(position_ms as f64 / 1000.);
        let title = match loc {
            UiLocale::ZhHans => format!("编辑 {ts} 的标记"),
            UiLocale::En => format!("Edit marker at {ts}"),
        };
        let content = vstack(10.)
            .w_full()
            .child(inp)
            .children(self.feedback(None))
            .child(color_row)
            .into_any_element();
        (title.into(), loc.pick("保存", "Save"), content)
    }

    fn open_url(&self) -> DialogParts {
        let loc = self.loc;
        let inp = self.input(
            "dlg-open-url",
            dialog_keys::URL,
            loc.pick("网址", "URL"),
            loc.pick(
                "粘贴视频、音频、图片或网页的网址",
                "Paste a video, audio, image or web page URL",
            ),
        );
        let content = vstack(12.)
            .w_full()
            .child(inp)
            .children(self.feedback(None))
            .children(super::plugin_runtime::sources::render_url_resolver_choice(
                self.model, self.cx,
            ))
            .into_any_element();
        (
            super::strings::chrome::open_stream_dialog_title(loc).into(),
            loc.pick("打开", "Open"),
            content,
        )
    }

    fn install_github_plugin(&self, progress: Option<&'static str>) -> DialogParts {
        let (loc, t) = (self.loc, self.t);
        let field = if progress.is_some() {
            // No editable field or active input handler while this receipt owns the draft.
            let raw = self
                .model
                .read(self.cx)
                .form_value(dialog_keys::GITHUB_PLUGIN_SPEC);
            hstack(0.)
                .w_full()
                .h(t.control_h_md)
                .px(px(8.))
                .rounded(t.radius_md)
                .border_1()
                .border_color(t.line_strong)
                .bg(t.window_bg)
                .child(
                    ellipsis_text(raw.to_owned())
                        .text_size(t.text_sm)
                        .text_color(t.text),
                )
                .into_any_element()
        } else {
            self.input(
                "dlg-gh-plugin-spec",
                dialog_keys::GITHUB_PLUGIN_SPEC,
                loc.pick("GitHub 仓库", "GitHub repository"),
                loc.pick(
                    "作者/仓库，或粘贴仓库网址",
                    "Owner/repository or GitHub repository URL",
                ),
            )
        };
        let feedback = if let Some(progress) = progress {
            Some(
                text_label(progress, t.text_sm, t.text_dim)
                    .id("github-install-progress")
                    .role(gpui::Role::Status)
                    .aria_label(progress)
                    .into_any_element(),
            )
        } else {
            self.feedback(Some(loc.pick(
                "下载后会先列出它要的权限，由你决定装不装",
                "After downloading, you can review permissions before installing.",
            )))
        };
        let content = vstack(10.)
            .w_full()
            .child(field)
            .children(feedback)
            .into_any_element();
        (
            loc.pick("从 GitHub 安装插件", "Install Plugin from GitHub")
                .into(),
            if self.error.is_some() {
                loc.pick("重试", "Retry")
            } else {
                loc.pick("下载", "Download")
            },
            content,
        )
    }

    fn switch_row(
        &self,
        id: &'static str,
        label: impl Into<SharedString>,
        hint: Option<&'static str>,
        checked: bool,
        change: impl Fn(&mut WindowShell, bool, &mut Context<WindowShell>) + 'static,
    ) -> AnyElement {
        let t = self.t;
        let label = label.into();
        let change = Rc::new(change);
        let switch_change = change.clone();
        let control = toggle(
            id,
            checked,
            t,
            None,
            model_listener(self.model, move |this, &next, _, cx| {
                switch_change(this, next, cx);
            }),
        );
        // The toggle stops its own click. The rest of the row makes the same request.
        hstack(10.)
            .id(super::kit::stable_element_id(
                "dialog-switch",
                (id, checked),
            ))
            .role(gpui::Role::Switch)
            .aria_label(label.clone())
            .aria_toggled(checked.into())
            .w_full()
            .py(px(8.))
            .border_b_1()
            .border_color(t.line)
            .cursor_pointer()
            .hover(|s| s.bg(t.hover))
            .child(
                vstack(2.)
                    .flex_1()
                    .min_w(px(0.))
                    .child(text_label(label, t.text_md, t.text))
                    .when_some(hint, |d, hint| {
                        d.child(text_label(hint, t.text_sm, t.text_dim))
                    }),
            )
            .child(control)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(model_listener(self.model, move |this, _, _, cx| {
                change(this, !checked, cx)
            }))
            .into_any_element()
    }

    fn confirm_uninstall(
        &self,
        target: PluginInstallTarget,
        plugin_name: String,
        keep_data: bool,
    ) -> DialogParts {
        let (loc, t) = (self.loc, self.t);
        let m = self.model.read(self.cx);
        let warnings = target
            .current(m.plugins().list())
            .map(|info| super::settings::dependency_warnings(m, info, t))
            .unwrap_or_default();
        let title = match loc {
            UiLocale::ZhHans => format!("卸载「{plugin_name}」"),
            UiLocale::En => format!("Uninstall “{plugin_name}”"),
        };
        let row = self.switch_row(
            "uninstall-keep-data",
            loc.pick(
                "保留登录信息和设置",
                "Keep sign-in information and settings",
            ),
            keep_data.then(|| {
                loc.pick(
                    "以后重装可以接着用",
                    "Pick up where you left off if you reinstall.",
                )
            }),
            keep_data,
            move |this, next, cx| {
                if let Some(BuiltinDialog::ConfirmUninstallPlugin {
                    target: current,
                    keep_data,
                    ..
                }) = &mut this.overlays.dialog
                    && *current == target
                    && *keep_data != next
                {
                    *keep_data = next;
                    this.notify_ui(cx);
                }
            },
        );
        let loss = loc.pick(
            "登录信息、插件设置和你给过的授权会一起删掉，不能恢复。",
            "Sign-in information, plugin settings and permissions will be permanently deleted.",
        );
        let content = vstack(12.)
            .w_full()
            .children(warnings)
            .when(!keep_data, |d| {
                d.child(text_label(loss, t.text_md, t.text_muted))
            })
            .child(div().w_full().border_t_1().border_color(t.line).child(row))
            .into_any_element();
        (title.into(), uninstall_action(loc, keep_data).0, content)
    }

    fn save_preset(
        &self,
        scope: PresetCaptureScope,
        cur_win_size: Option<(f32, f32)>,
    ) -> DialogParts {
        let (loc, t) = (self.loc, self.t);
        let row = |id, label: String, option: CaptureOption| {
            self.switch_row(
                id,
                label,
                None,
                option.value(scope),
                move |this, next, cx| {
                    if set_capture_option(this.overlays.dialog.as_mut(), option, next) {
                        this.overlays.dialog_error = None;
                        this.notify_ui(cx);
                    }
                },
            )
        };
        let choices = vstack(0.)
            .w_full()
            .border_t_1()
            .border_color(t.line)
            .child(row(
                "preset-scope-layout",
                p_str::scope_layout_label(loc).into(),
                CaptureOption::Layout,
            ))
            .when(scope.layout, |d| {
                d.child(row(
                    "preset-scope-window-size",
                    p_str::scope_window_size_label(loc, cur_win_size),
                    CaptureOption::WindowSize,
                ))
            })
            .child(row(
                "preset-scope-playback",
                p_str::scope_playback_label(loc).into(),
                CaptureOption::Playback,
            ))
            .child(row(
                "preset-scope-plugins",
                p_str::scope_plugins_label(loc).into(),
                CaptureOption::Plugins,
            ));
        let content = vstack(10.)
            .w_full()
            .child(self.input(
                "dlg-preset-name",
                dialog_keys::PRESET_NAME,
                p_str::name_label(loc),
                p_str::name_placeholder(loc),
            ))
            .children(self.feedback(None))
            .child(choices)
            .into_any_element();
        (
            p_str::save_new_action(loc).into(),
            p_str::save_dialog_submit(loc),
            content,
        )
    }

    fn edit_preset(&self, id: &str) -> DialogParts {
        let loc = self.loc;
        let title = self
            .model
            .read(self.cx)
            .app
            .find_preset(id)
            .map(|preset| p_str::edit_dialog_title(loc, &preset.name))
            .unwrap_or_else(|| loc.pick("编辑预设", "Edit Preset").to_owned());
        let content = vstack(10.)
            .w_full()
            .child(self.input(
                "dlg-preset-name",
                dialog_keys::PRESET_NAME,
                loc.pick("预设名称", "Preset name"),
                p_str::name_label(loc),
            ))
            .child(self.input(
                "dlg-preset-desc",
                dialog_keys::PRESET_DESC,
                loc.pick("预设说明", "Preset description"),
                p_str::desc_placeholder(loc),
            ))
            .children(self.feedback(None))
            .into_any_element();
        (title.into(), p_str::save_dialog_submit(loc), content)
    }

    fn portable_config_import(
        &self,
        mode: PortableImportPromptMode,
        candidate: &PortableImportCandidate,
    ) -> DialogParts {
        let (loc, t) = (self.loc, self.t);
        let startup = mode == PortableImportPromptMode::Startup;
        let overwrite = candidate.target_has_existing_data;
        let items = s_bk::portable_profile_file_summary(loc, &candidate.available_files);
        let title = if startup {
            loc.pick("把本机的 Iris 设置带过来", "Bring over your Iris settings")
        } else {
            loc.pick("从本机带入设置", "Import settings from this computer")
        };
        // Keep the source path available on hover without a separate directory row.
        let details = format!(
            "{}\n{} · {}\n{} {}",
            if startup {
                s_bk::portable_import_startup_lead(loc)
            } else {
                s_bk::portable_import_manual_lead(loc)
            },
            s_bk::portable_import_source_label(loc),
            candidate.source_dir.display(),
            s_bk::portable_import_items_label(loc),
            items
        );
        let summary = portable_summary(loc, &items, overwrite);
        let later = loc.pick(
            "账号登录和插件不会带过来。以后也能在设置里带入。",
            "Sign-ins and plugins aren’t copied. You can import later in Settings.",
        );
        let content = vstack(10.)
            .w_full()
            .child(
                text_label(summary, t.text_md, t.text_muted)
                    .id("portable-summary")
                    .role(gpui::Role::Group)
                    .aria_label(if startup {
                        s_bk::portable_import_startup_title(loc)
                    } else {
                        s_bk::portable_import_manual_title(loc)
                    })
                    .aria_description(if overwrite {
                        s_bk::portable_import_manual_overwrite_warning(loc)
                    } else {
                        s_bk::portable_import_copy_safety_note(loc)
                    })
                    .tooltip(tip_in(t, details, None)),
            )
            .when(startup, |d| {
                d.child(
                    text_label(later, t.text_sm, t.text_dim)
                        .id("portable-later")
                        .tooltip(tip_in(
                            t,
                            s_bk::portable_import_startup_later_hint(loc),
                            None,
                        )),
                )
            })
            .children(self.feedback(None))
            .into_any_element();
        let submit = if overwrite {
            loc.pick("盖掉并带入", "Overwrite & Import")
        } else if self.error.is_some() {
            loc.pick("重试", "Retry")
        } else {
            loc.pick("带过来", "Import")
        };
        (title.into(), submit, content)
    }
}

fn portable_error(loc: UiLocale, err: &PortableImportError) -> String {
    if let PortableImportError::InvalidSourceFile { file, .. }
    | PortableImportError::UnreadableSource { file, .. } = err
        && let Some(kind) = PortableProfileFile::ALL
            .into_iter()
            .find(|kind| kind.file_name() == *file)
    {
        let item = s_bk::portable_profile_file_label(loc, kind);
        return match loc {
            UiLocale::ZhHans => format!("本机的{item}文件读不出来，什么都没改。修好后再试"),
            UiLocale::En => format!(
                "Couldn’t read {item} on this computer. Nothing changed. Repair the file and retry."
            ),
        };
    }
    s_bk::portable_import_error_message(loc, err)
}

fn portable_summary(loc: UiLocale, items: &str, overwrite: bool) -> String {
    match (loc, overwrite) {
        (UiLocale::ZhHans, false) => format!("{items}会复制过来，原来的不动。"),
        (UiLocale::ZhHans, true) => {
            format!("将带入{items}。便携版里已有的同名文件会被覆盖，不能恢复。本机的不动。")
        }
        (UiLocale::En, false) => {
            format!("Iris will copy {items} from this computer and leave the originals unchanged.")
        }
        (UiLocale::En, true) => format!(
            "Import {items}. Matching portable files will be permanently overwritten. Originals on this computer won’t change."
        ),
    }
}

#[derive(Clone, Copy)]
enum CaptureOption {
    Layout,
    WindowSize,
    Playback,
    Plugins,
}

impl CaptureOption {
    fn value(self, scope: PresetCaptureScope) -> bool {
        match self {
            Self::Layout => scope.layout,
            Self::WindowSize => scope.window_size,
            Self::Playback => scope.playback,
            Self::Plugins => scope.plugins,
        }
    }
}

fn has_capture_scope(scope: PresetCaptureScope) -> bool {
    scope.layout || scope.playback || scope.plugins
}

// A pending press on the size row must not re-enable it after Layout hides it.
fn set_capture_option(
    dialog: Option<&mut BuiltinDialog>,
    option: CaptureOption,
    next: bool,
) -> bool {
    let Some(BuiltinDialog::SavePreset { scope }) = dialog else {
        return false;
    };
    if option.value(*scope) == next {
        return false;
    }
    match option {
        CaptureOption::Layout => {
            scope.layout = next;
            scope.window_size &= next;
        }
        CaptureOption::WindowSize if scope.layout => scope.window_size = next,
        CaptureOption::WindowSize => return false,
        CaptureOption::Playback => scope.playback = next,
        CaptureOption::Plugins => scope.plugins = next,
    }
    true
}

fn validate_preset_form(loc: UiLocale, name: &str, desc: &str) -> Option<&'static str> {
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
    None
}

fn uninstall_action(loc: UiLocale, keep_data: bool) -> (&'static str, bool) {
    if keep_data {
        (loc.pick("卸载", "Uninstall"), false)
    } else {
        (loc.pick("全部删除", "Delete All"), true)
    }
}

fn submit_is_dangerous(dialog: &BuiltinDialog, loc: UiLocale) -> bool {
    match dialog {
        BuiltinDialog::ConfirmUninstallPlugin { keep_data, .. } => {
            uninstall_action(loc, *keep_data).1
        }
        BuiltinDialog::PortableConfigImport { candidate, .. } => candidate.target_has_existing_data,
        _ => false,
    }
}

pub(super) fn render_builtin_dialog(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let dialog = m.builtin_dialog_for(window)?.clone();
    let block = m.submit_block(&dialog);
    let dialog_error = match block {
        Some(SubmitBlock::Error(error)) => Some(error.into()),
        Some(SubmitBlock::Busy) => None,
        _ => m.overlays.dialog_error.clone(),
    };
    let t = ThemeTokens::of(cx);
    let vp = window.viewport_size();
    let scrim_top_px = if m.overlays.dialog_in_settings {
        px(0.)
    } else {
        m.modal_scrim_top(t)
    };
    let scrim_top = f32::from(scrim_top_px);
    let scale = t.ui_scale.max(1.0);
    let modal_w = (f32::from(vp.width) - 32.).clamp(0., (440. * scale).round());
    let max_h = (f32::from(vp.height) - scrim_top - 32.).clamp(0., (520. * scale).round());

    let cancel_cb: ModalCallback<WindowShell> = Rc::new(|this, w, cx| {
        if this.builtin_dialog_for(w).is_some() {
            this.close_builtin_dialog(w, cx);
        }
    });
    // Never retain a download receipt in a rendered callback. Escape and
    // closing Settings must release it immediately, before another paint.
    let submit_cb: ModalCallback<WindowShell> =
        if matches!(dialog, BuiltinDialog::DownloadingGithubPlugin(_)) {
            Rc::new(|_, _, _| {})
        } else {
            let displayed = dialog.clone();
            Rc::new(move |this, w, cx| {
                if this.builtin_dialog_for(w) == Some(&displayed) {
                    this.submit_builtin_dialog(w, cx);
                }
            })
        };

    let dcx = DialogCx {
        model,
        window,
        cx,
        loc,
        t,
        on_enter: submit_cb.clone(),
        error: dialog_error,
    };
    let busy = matches!(block, Some(SubmitBlock::Busy));
    let is_danger = submit_is_dangerous(&dialog, loc);
    let session_key: SharedString = match &dialog {
        BuiltinDialog::OpenUrl => "open-url".into(),
        BuiltinDialog::JumpToTime => "jump-to-time".into(),
        BuiltinDialog::EditTimeMarker { id, .. } => format!("edit-marker:{id}").into(),
        BuiltinDialog::InstallGithubPlugin | BuiltinDialog::DownloadingGithubPlugin(_) => {
            "install-github-plugin".into()
        }
        BuiltinDialog::ConfirmUninstallPlugin { target, .. } => {
            format!("confirm-uninstall:{}", super::kit::stable_ui_hash(target)).into()
        }
        BuiltinDialog::SavePreset { .. } => "save-preset".into(),
        BuiltinDialog::EditPreset { id } => format!("edit-preset:{id}").into(),
        BuiltinDialog::PortableConfigImport { mode, .. } => {
            format!("portable-import:{mode:?}").into()
        }
    };
    let mut cancel_label = loc.pick("取消", "Cancel");
    let mut cancel_hint = None;
    let mut submit_hint = None;
    let submit_key = match &dialog {
        BuiltinDialog::ConfirmUninstallPlugin { keep_data, .. } => Some(u64::from(*keep_data)),
        BuiltinDialog::PortableConfigImport { candidate, .. } => {
            Some(super::kit::stable_ui_hash((
                &candidate.source_dir,
                &candidate.target_dir,
                candidate.target_has_existing_data,
                &candidate.available_files,
            )))
        }
        _ => None,
    };
    let (title, submit_label, body) = match dialog {
        BuiltinDialog::OpenUrl => dcx.open_url(),
        BuiltinDialog::JumpToTime => {
            let st = m.playback_view().state();
            dcx.jump_to_time(st.time_pos, st.duration)
        }
        BuiltinDialog::EditTimeMarker {
            id,
            position_ms,
            color,
            ..
        } => dcx.edit_time_marker(id, position_ms, color),
        BuiltinDialog::InstallGithubPlugin => dcx.install_github_plugin(None),
        BuiltinDialog::DownloadingGithubPlugin(request) => {
            dcx.install_github_plugin(Some(if request.reviewing() {
                loc.pick("正在检查安装包", "Checking package")
            } else {
                loc.pick("正在下载", "Downloading")
            }))
        }
        BuiltinDialog::ConfirmUninstallPlugin {
            target,
            plugin_name,
            keep_data,
        } => dcx.confirm_uninstall(target, plugin_name, keep_data),
        BuiltinDialog::SavePreset { scope } => {
            dcx.save_preset(scope, m.current_window_size_for_preset(Some(window)))
        }
        BuiltinDialog::EditPreset { id } => dcx.edit_preset(&id),
        BuiltinDialog::PortableConfigImport { mode, candidate } => {
            if mode == PortableImportPromptMode::Startup {
                cancel_label = loc.pick("从头开始", "Start Fresh");
                cancel_hint = Some(s_bk::portable_import_decline_fresh(loc).into());
            }
            submit_hint = Some(
                if candidate.target_has_existing_data {
                    s_bk::portable_import_manual_overwrite_submit(loc)
                } else if mode == PortableImportPromptMode::Startup {
                    s_bk::portable_import_submit_copy(loc)
                } else {
                    s_bk::portable_import_manual_submit(loc)
                }
                .into(),
            );
            dcx.portable_config_import(mode, &candidate)
        }
    };

    let mut spec = ModalShellSpec::dialog(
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
    .with_session_key(session_key)
    .with_submit_danger(is_danger)
    .with_submit_busy(busy);
    spec.plain = true;
    if let Some(footer) = &mut spec.footer {
        footer.submit_key = submit_key;
        footer.cancel_hint = cancel_hint;
        footer.submit_hint = submit_hint;
        if let Some(SubmitBlock::Error(reason) | SubmitBlock::Hint(reason)) = block {
            footer.submit_disabled_reason = Some(reason.into());
        }
    }
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let spec = spec.with_footer_probes(Default::default(), m.chrome.probes.dialog_submit.clone());
    Some(modal_shell(model, spec, t, cx))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_fields_reject_whitespace_but_markers_can_have_no_note() {
        for (dialog, key) in [
            (BuiltinDialog::OpenUrl, dialog_keys::URL),
            (BuiltinDialog::JumpToTime, dialog_keys::JUMP_TIME),
            (
                BuiltinDialog::InstallGithubPlugin,
                dialog_keys::GITHUB_PLUGIN_SPEC,
            ),
            (
                BuiltinDialog::SavePreset {
                    scope: PresetCaptureScope::default(),
                },
                dialog_keys::PRESET_NAME,
            ),
            (
                BuiltinDialog::EditPreset { id: "test".into() },
                dialog_keys::PRESET_NAME,
            ),
        ] {
            assert_eq!(dialog_input_key(&dialog), Some(key));
            assert!(dialog.has_input(key));
            for loc in [UiLocale::ZhHans, UiLocale::En] {
                for blank in ["", " \t\n", "\u{3000}"] {
                    assert!(empty_input_reason(&dialog, loc, blank).is_some());
                }
                assert!(empty_input_reason(&dialog, loc, " a ").is_none());
            }
        }
        let marker = BuiltinDialog::EditTimeMarker {
            id: "m".into(),
            position_ms: 700_000,
            label: String::new(),
            color: None,
        };
        assert!(empty_input_reason(&marker, UiLocale::En, "").is_none());
        assert_eq!(COLOR_LABELS.len(), 8);
    }

    #[test]
    fn jump_requires_seekable_media_and_preserves_input_syntax() {
        assert!(!seekable_duration(true, 100.));
        for duration in [0., -1., f64::NAN, f64::INFINITY] {
            assert!(!seekable_duration(false, duration));
        }
        assert!(seekable_duration(false, 1560.));
        for (raw, expected) in [
            ("12:30", 750.),
            ("45%", 702.),
            ("+30", 70.),
            ("-15", 25.),
            ("90", 90.),
            ("0:01:02", 62.),
        ] {
            assert_eq!(jump_target(UiLocale::En, raw, 40., 1560.), Ok(expected));
        }
        for loc in [UiLocale::ZhHans, UiLocale::En] {
            assert!(
                jump_target(loc, "32:00", 40., 1560.)
                    .unwrap_err()
                    .contains("26:00")
            );
            assert!(
                jump_target(loc, "12:60", 40., 1560.)
                    .unwrap_err()
                    .contains("12:30")
            );
        }
    }

    #[test]
    fn only_removing_plugin_data_gets_the_destructive_action() {
        assert_eq!(uninstall_action(UiLocale::En, true), ("Uninstall", false));
        assert_eq!(uninstall_action(UiLocale::En, false), ("Delete All", true));
        assert_eq!(uninstall_action(UiLocale::ZhHans, true), ("卸载", false));
        assert_eq!(
            uninstall_action(UiLocale::ZhHans, false),
            ("全部删除", true)
        );
    }

    #[test]
    fn description_is_only_an_edit_field_and_text_limits_are_in_bytes() {
        let save = BuiltinDialog::SavePreset {
            scope: PresetCaptureScope::default(),
        };
        let edit = BuiltinDialog::EditPreset { id: "test".into() };
        assert!(!save.has_input(dialog_keys::PRESET_DESC));
        assert!(edit.has_input(dialog_keys::PRESET_DESC));
        let loc = UiLocale::En;
        assert_eq!(validate_preset_form(loc, "Night", ""), None);
        assert_eq!(
            validate_preset_form(loc, &"字".repeat(22), ""),
            Some(p_str::name_too_long_error(loc))
        );
        assert_eq!(
            validate_preset_form(loc, "Night", &"字".repeat(54)),
            Some(p_str::desc_too_long_error(loc))
        );
        assert_eq!(
            validate_preset_form(loc, "Night", "a\u{202e}b"),
            Some(p_str::text_control_error(loc))
        );
    }

    #[test]
    fn preset_choices_from_one_frame_preserve_other_switches_and_hide_window_size() {
        use CaptureOption::*;
        let mut dialog = BuiltinDialog::SavePreset {
            scope: PresetCaptureScope::default(),
        };
        assert!(set_capture_option(Some(&mut dialog), WindowSize, true));
        assert!(set_capture_option(Some(&mut dialog), Playback, false));
        assert!(set_capture_option(Some(&mut dialog), Layout, false));
        assert!(!set_capture_option(Some(&mut dialog), WindowSize, true));
        assert!(!set_capture_option(Some(&mut dialog), Layout, false));
        assert!(set_capture_option(Some(&mut dialog), Plugins, false));
        let BuiltinDialog::SavePreset { scope } = dialog else {
            panic!("preset was replaced")
        };
        assert!(!scope.window_size && !has_capture_scope(scope));
        assert!(set_capture_option(Some(&mut dialog), Layout, true));
        let BuiltinDialog::SavePreset { scope } = dialog else {
            panic!("preset was replaced")
        };
        assert!(!scope.window_size && scope.layout && !scope.playback && !scope.plugins);
    }

    #[test]
    fn stale_preset_request_cannot_reopen_or_replace_a_dialog() {
        let mut dialog = BuiltinDialog::OpenUrl;
        assert!(!set_capture_option(None, CaptureOption::Plugins, false));
        assert!(!set_capture_option(
            Some(&mut dialog),
            CaptureOption::Playback,
            false
        ));
        assert!(matches!(dialog, BuiltinDialog::OpenUrl));
    }

    #[test]
    fn portable_summary_lists_actual_files_and_only_reports_untouched_data_for_source_errors() {
        let files = [PortableProfileFile::Settings, PortableProfileFile::Keymap];
        for (loc, overwrite, unchanged) in [
            (UiLocale::En, "overwritten", "Nothing changed"),
            (UiLocale::ZhHans, "覆盖", "什么都没改"),
        ] {
            let items = s_bk::portable_profile_file_summary(loc, &files);
            let copy = portable_summary(loc, &items, false);
            assert!(copy.contains(&items) && !copy.contains(overwrite));
            assert!(portable_summary(loc, &items, true).contains(overwrite));
            let bad = PortableImportError::InvalidSourceFile {
                file: PortableProfileFile::Presets.file_name(),
                reason: String::new(),
            };
            let failed = portable_error(loc, &bad);
            assert!(failed.contains(unchanged));
            assert!(failed.contains(s_bk::portable_profile_file_label(
                loc,
                PortableProfileFile::Presets
            )));
            assert!(
                !portable_error(
                    loc,
                    &PortableImportError::RollbackIncomplete(vec!["settings.conf"])
                )
                .contains(unchanged)
            );
        }
    }

    #[test]
    fn portable_config_import_dialog_has_no_text_input_and_distinct_modes() {
        use std::path::PathBuf;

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
        assert!(!submit_is_dangerous(&startup, UiLocale::ZhHans));
        let mut overwrite = manual;
        if let BuiltinDialog::PortableConfigImport { candidate, .. } = &mut overwrite {
            candidate.target_has_existing_data = true;
        }
        assert!(submit_is_dangerous(&overwrite, UiLocale::En));
    }
}
