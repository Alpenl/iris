//! Settings → General → Backup & Restore.
//!
//! Exports and restores selected settings, shortcuts, presets and bookmarks
//! via JSON files or clipboard while strictly excluding credentials,
//! plugin secrets/cookies, watch history, and queue data.

use crate::ui::strings::feedback;
use std::io::Read as _;
use std::time::Instant;

use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, IntoElement, ParentElement, PathPromptOptions,
    Styled, Window, prelude::FluentBuilder,
};
use iris_core::backup::{BackupError, BackupSelection, MAX_BACKUP_BYTES, write_backup_file};
use iris_core::keymap::Keymap;
use iris_core::locale::UiLocale;

use super::super::WindowShell;
use super::super::dialogs::confirm::DestructiveAction;
use super::super::kit::copy::CopyButton;
use super::super::kit::form::{chip_button, setting_row, toggle};
use super::super::kit::{Button, ButtonSize, ButtonVariant, hstack, text_label, vstack};
use super::super::state::{GeneralView, SettingsTab};
use super::super::strings::settings::{self as s_str, backup as s_bk};
use super::super::views::model_listener;
use super::super::window_manager::{ProfileRequest, WindowManager};
use super::{Rows, Setting};

use crate::platform::prompt_for_save_path;
use crate::theme::ThemeTokens;

fn read_bounded_file(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let mut buf = Vec::new();
    file.take((MAX_BACKUP_BYTES + 1) as u64)
        .read_to_end(&mut buf)?;
    Ok(buf)
}

/// The dialog owns exactly the bytes it inspected, including for a clipboard
/// restore. Keep the original request for cross-window write ordering.
pub(crate) struct BackupRestore {
    bytes: Vec<u8>,
    request: ProfileRequest,
    present: BackupSelection,
    shortcuts: Option<Keymap>,
}

fn selected_sections(
    bytes: &[u8],
    selection: BackupSelection,
) -> Result<BackupSelection, BackupError> {
    let bundle = iris_core::backup::inspect_selected_backup(bytes, selection)?;
    Ok(BackupSelection {
        settings: bundle.settings.is_some(),
        keymap: bundle.keymap.is_some(),
        bookmarks: bundle.bookmarks.is_some(),
        presets: bundle.presets.is_some(),
    })
}

fn still_selected(
    selected: BackupSelection,
    original: BackupSelection,
    present: BackupSelection,
    remaining: Option<BackupSelection>,
) -> bool {
    selected == original
        && remaining.is_some_and(|live| {
            present.any()
                && (!present.settings || live.settings)
                && (!present.keymap || live.keymap)
                && (!present.presets || live.presets)
                && (!present.bookmarks || live.bookmarks)
        })
}

impl BackupRestore {
    pub(in crate::ui) fn warning(&self, loc: UiLocale) -> String {
        s_bk::confirm_restore_warning(
            loc,
            self.present,
            self.shortcuts
                .as_ref()
                .map_or(0, Keymap::custom_target_count),
        )
    }

    pub(in crate::ui) fn current(
        &self,
        shell: &WindowShell,
        cx: &mut Context<WindowShell>,
    ) -> bool {
        shell.overlays.settings_open
            && shell.overlays.settings_tab == SettingsTab::General
            && matches!(
                shell.overlays.general_view,
                GeneralView::Backup | GeneralView::BackupAdvanced
            )
            && self
                .shortcuts
                .as_ref()
                .is_none_or(|snapshot| snapshot == shell.keymap())
            && still_selected(
                shell.overlays.backup_selection,
                self.request.selected,
                self.present,
                WindowManager::profile_imports(cx).remaining(&self.request, shell.app.workbench()),
            )
    }

    pub(in crate::ui) fn apply(
        &self,
        shell: &mut WindowShell,
        window: &mut Window,
        cx: &mut Context<WindowShell>,
    ) {
        shell.restore_selected_backup(&self.bytes, &self.request, self.present, window, cx);
    }
}

impl WindowShell {
    /// The disposable updater harness issues an explicit settings-only restore.
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) fn debug_profile_backup(
        &mut self,
        path: &std::path::Path,
        restore: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let selection = BackupSelection {
            settings: true,
            keymap: false,
            presets: false,
            bookmarks: false,
        };
        if restore {
            let Ok(bytes) = read_bounded_file(path) else {
                return false;
            };
            let request = WindowManager::profile_imports(cx).begin(self.app.workbench(), selection);
            self.restore_selected_backup(&bytes, &request, selection, window, cx);
            true
        } else {
            self.app
                .export_profile_bundle_json(env!("CARGO_PKG_VERSION"), selection)
                .and_then(|json| write_backup_file(path, &json))
                .is_ok()
        }
    }

    fn restore_selected_backup(
        &mut self,
        bytes: &[u8],
        request: &ProfileRequest,
        sel: BackupSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_privacy = self.settings().privacy_mode;
        match self.with_font_sync(|app| app.import_profile_bundle_bytes(bytes, sel, Instant::now()))
        {
            Ok((outcome, plugin_out)) => {
                WindowManager::profile_imports(cx).restored(
                    request,
                    &outcome.summary,
                    self.app.workbench(),
                );
                self.overlays
                    .finish_profile_import(&mut self.text_inputs, outcome.settings_changed);
                self.reconcile_input_focus(window, cx);
                self.apply_privacy_transition(was_privacy, cx);
                if !was_privacy && self.settings().privacy_mode {
                    crate::platform::clear_os_recent_documents();
                }
                self.apply_workbench_changes(outcome.workbench, Some(window), cx);
                self.apply_plugin_outcome(plugin_out, Some(window), cx);
                self.reconcile_plugin_presets(Some(window), cx);
                let wid = self.window_id;
                cx.defer(move |cx| WindowManager::broadcast_store_sync(wid, cx));
                let loc = self.ui_locale();
                self.show_toast(s_bk::restored_summary_toast(loc, &outcome.summary), cx);
            }
            Err(err) => {
                if matches!(
                    err,
                    BackupError::RollbackIncomplete(_) | BackupError::WriteBlocked(_)
                ) {
                    // Propagate the write guards even though no imported values were applied.
                    WindowManager::sync_workbench(self, cx);
                    self.notify_ui(cx);
                }
                let loc = self.ui_locale();
                self.show_error_toast(s_bk::backup_error_message(loc, &err), cx);
            }
        }
    }

    fn prompt_export_backup_file(&mut self, cx: &mut Context<Self>) {
        let sel = self.overlays.backup_selection;
        let json = match self
            .app
            .export_profile_bundle_json(env!("CARGO_PKG_VERSION"), sel)
        {
            Ok(json) => json,
            Err(err) => {
                let loc = self.ui_locale();
                self.show_error_toast(s_bk::backup_error_message(loc, &err), cx);
                return;
            }
        };
        let dir = self.app.default_playlist_export_dir();
        let rx = prompt_for_save_path(cx, &dir, "iris-profile-backup.json");
        cx.spawn(async move |this, cx| {
            let raw_path = match super::super::await_save_dialog(&dir, rx, || {
                Some(cx.update(|cx| {
                    prompt_for_save_path(cx, std::path::Path::new(""), "iris-profile-backup.json")
                }))
            })
            .await
            {
                Ok(Some(raw_path)) => raw_path,
                Ok(None) => return,
                Err(_) => {
                    let _ = this.update(cx, |this, cx| {
                        let loc = this.ui_locale();
                        this.show_error_toast(feedback::open_save_dialog_failed(loc), cx);
                    });
                    return;
                }
            };
            if this.upgrade().is_none() {
                return;
            }
            let res = cx
                .background_executor()
                .spawn(async move { write_backup_file(&raw_path, &json) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let loc = this.ui_locale();
                match res {
                    Ok(()) => this.show_toast(s_bk::exported_file_toast(loc), cx),
                    Err(BackupError::Io(msg)) => {
                        log::warn!("saving config backup failed: {msg}");
                        this.show_error_toast(s_bk::write_backup_file_failed(loc), cx);
                    }
                    Err(err) => this.show_error_toast(s_bk::backup_error_message(loc, &err), cx),
                }
            });
        })
        .detach();
    }

    fn prompt_import_backup_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let loc = self.ui_locale();
        let selection = self.overlays.backup_selection;
        let request = WindowManager::profile_imports(cx).begin(self.app.workbench(), selection);
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(s_bk::import_dialog_prompt(loc).into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let loaded: Result<_, fn(UiLocale) -> &'static str> = match rx.await {
                Ok(Ok(Some(paths))) => {
                    let Some(path) = paths.into_iter().next() else {
                        return;
                    };
                    cx.background_executor()
                        .spawn(async move { read_bounded_file(&path) })
                        .await
                        .map_err(|err| {
                            log::warn!("reading config backup failed: {err}");
                            s_bk::read_backup_file_failed as fn(UiLocale) -> &'static str
                        })
                }
                Ok(Ok(None)) => return,
                Ok(Err(err)) => {
                    log::warn!("opening backup file picker failed: {err:#}");
                    Err(s_bk::open_import_dialog_failed)
                }
                Err(_) => {
                    log::warn!("backup file picker channel closed");
                    Err(s_bk::open_import_dialog_failed)
                }
            };
            let _ = this.update_in(cx, |this, window, cx| match loaded {
                Ok(bytes) => this.confirm_backup(bytes, request, window, cx),
                Err(message) => {
                    if WindowManager::profile_imports(cx)
                        .remaining(&request, this.app.workbench())
                        .is_some()
                    {
                        this.show_error_toast(message(this.ui_locale()), cx);
                    }
                }
            });
        })
        .detach();
    }

    // Confirm the actual validated sections, after the file picker. Keep these
    // exact bytes and the original request across the asynchronous prompt.
    fn confirm_backup(
        &mut self,
        bytes: Vec<u8>,
        request: ProfileRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_settings_window(window) || self.overlays.backup_selection != request.selected {
            return;
        }
        let Some(selection) =
            WindowManager::profile_imports(cx).remaining(&request, self.app.workbench())
        else {
            return;
        };
        let present = match selected_sections(&bytes, selection) {
            Ok(present) => present,
            Err(err) => {
                self.show_error_toast(s_bk::backup_error_message(self.ui_locale(), &err), cx);
                return;
            }
        };
        self.confirm_action(
            DestructiveAction::RestoreBackup(BackupRestore {
                bytes,
                request,
                present,
                shortcuts: present.keymap.then(|| self.keymap().clone()),
            }),
            window,
            cx,
        );
    }
}

pub(super) fn render_backup_section(
    model: &Entity<WindowShell>,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let m = model.read(cx);
    let selection = m.overlays.backup_selection;
    let protected = m.app.workbench().is_presets_write_blocked();
    let option =
        |id: &'static str, label: &'static str, field: fn(&mut BackupSelection) -> &mut bool| {
            let mut copy = selection;
            let checked = *field(&mut copy);
            setting_row(
                label,
                "",
                toggle(
                    id,
                    checked,
                    t,
                    None,
                    model_listener(model, move |this, &next, _, cx| {
                        *field(&mut this.overlays.backup_selection) = next;
                        this.notify_ui(cx);
                    }),
                ),
                t,
            )
        };
    let unavailable = !selection.any() || (protected && selection.presets);
    let reason = if !selection.any() {
        s_bk::keep_one_section(loc)
    } else {
        s_bk::presets_protected(loc)
    };
    vstack(10.)
        .w_full()
        .child(text_label(
            s_bk::backup_section_title(loc),
            t.text_sm,
            t.text_dim,
        ))
        .child(option(
            "backup-toggle-settings",
            s_bk::settings_label(loc),
            |s| &mut s.settings,
        ))
        .child(option(
            "backup-toggle-keymap",
            s_bk::keymap_label(loc),
            |s| &mut s.keymap,
        ))
        .child(option(
            "backup-toggle-presets",
            s_bk::presets_label(loc),
            |s| &mut s.presets,
        ))
        .when(protected, |d| {
            d.child(text_label(
                s_bk::presets_protected(loc),
                t.text_sm,
                t.danger,
            ))
        })
        .child(option(
            "backup-toggle-bookmarks",
            s_bk::bookmarks_label(loc),
            |s| &mut s.bookmarks,
        ))
        .child(
            hstack(8.)
                .flex_wrap()
                .justify_end()
                .child(
                    chip_button("backup-import-file", s_bk::import_file_btn(loc), false, t)
                        .disabled_with_tip(
                            unavailable,
                            reason,
                            crate::ui::kit::tip_in(t, s_bk::import_file_btn(loc), None),
                        )
                        .on_click(model_listener(model, |this, _, w, cx| {
                            if this.overlays.backup_selection.any() {
                                this.prompt_import_backup_file(w, cx);
                            }
                        })),
                )
                .child(
                    Button::text(
                        "backup-export-file",
                        s_bk::export_file_btn(loc),
                        ButtonVariant::Primary,
                        ButtonSize::Md,
                        t,
                    )
                    .disabled_with_tip(
                        unavailable,
                        reason,
                        crate::ui::kit::tip_in(t, s_bk::export_file_btn(loc), None),
                    )
                    .on_click(model_listener(model, |this, _, _, cx| {
                        if this.overlays.backup_selection.any() {
                            this.prompt_export_backup_file(cx);
                        }
                    })),
                ),
        )
        .child(text_label(
            s_bk::backup_section_hint(loc),
            t.text_sm,
            t.text_dim,
        ))
        .into_any_element()
}

pub(super) fn clipboard_actions(
    rows: &mut Rows,
    model: &Entity<WindowShell>,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) {
    let m = model.read(cx);
    let selection = m.overlays.backup_selection;
    if !selection.any() || selection.presets && m.app.workbench().is_presets_write_blocked() {
        let reason = if !selection.any() {
            s_bk::keep_one_section(loc)
        } else {
            s_bk::presets_protected(loc)
        };
        for item in [Setting::Clipboard, Setting::Paste] {
            rows.push(item, setting_row(item.title(loc), reason, gpui::div(), t));
        }
        return;
    }
    let copy = CopyButton::new(
        "backup-copy-json",
        s_bk::copy_bundle_btn(loc),
        loc,
        t,
        model,
        |this, cx| {
            let sel = this.overlays.backup_selection;
            match this
                .app
                .export_profile_bundle_json(env!("CARGO_PKG_VERSION"), sel)
            {
                Ok(json) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(json));
                    true
                }
                Err(err) => {
                    this.show_error_toast(s_bk::backup_error_message(this.ui_locale(), &err), cx);
                    false
                }
            }
        },
    );
    let restore = chip_button(
        "backup-import-clipboard",
        loc.pick("还原", "Restore"),
        false,
        t,
    )
    .on_click(model_listener(model, |this, _, w, cx| {
        let Some(raw) = cx.read_from_clipboard().and_then(|c| c.text()) else {
            this.show_error_toast(s_str::clipboard_no_text(this.ui_locale()), cx);
            return;
        };
        let request = WindowManager::profile_imports(cx)
            .begin(this.app.workbench(), this.overlays.backup_selection);
        this.confirm_backup(raw.into_bytes(), request, w, cx);
    }));
    rows.push(
        Setting::Clipboard,
        setting_row(Setting::Clipboard.title(loc), "", copy, t),
    );
    rows.push(
        Setting::Paste,
        setting_row(Setting::Paste.title(loc), "", restore, t),
    );
}

#[cfg(test)]
mod tests {
    use super::{BackupSelection, UiLocale, s_bk, selected_sections, still_selected};

    #[test]
    fn restore_uses_only_validated_sections_and_rejects_partial_supersession() {
        let bytes = br#"{"schema_version":1,"app_version":"0.0.1","sections":{"settings_conf":"theme_id = daylight","keymap_json":"broken","bookmarks":[]}}"#;
        let selected = BackupSelection {
            keymap: false,
            ..BackupSelection::all()
        };
        let present = selected_sections(bytes, selected).unwrap();
        assert_eq!(
            present,
            BackupSelection {
                presets: false,
                ..selected
            }
        );
        assert!(selected_sections(bytes, BackupSelection::all()).is_err());
        assert!(selected_sections(b"{", selected).is_err());
        assert!(still_selected(selected, selected, present, Some(selected)));
        // A later presets-only save did not touch any section in this file.
        assert!(still_selected(selected, selected, present, Some(present)));
        let replaced = BackupSelection {
            bookmarks: false,
            ..selected
        };
        assert!(!still_selected(selected, selected, present, Some(replaced)));
        assert!(!still_selected(replaced, selected, present, Some(selected)));
        assert!(!still_selected(selected, selected, present, None));
    }

    #[test]
    fn restore_confirmation_names_only_selected_sections() {
        for locale in [UiLocale::ZhHans, UiLocale::En] {
            for bits in 1..16 {
                let selection = BackupSelection {
                    settings: bits & 1 != 0,
                    keymap: bits & 2 != 0,
                    presets: bits & 4 != 0,
                    bookmarks: bits & 8 != 0,
                };
                let warning = s_bk::confirm_restore_warning(locale, selection, 7);
                assert_eq!(warning.contains('7'), selection.keymap);
                assert_eq!(
                    warning.contains(s_bk::settings_label(locale)),
                    selection.settings
                );
                assert_eq!(
                    warning.contains(s_bk::keymap_label(locale)),
                    selection.keymap
                );
                assert_eq!(
                    warning.contains(s_bk::presets_label(locale)),
                    selection.presets
                );
                assert_eq!(
                    warning.contains(s_bk::bookmarks_label(locale)),
                    selection.bookmarks
                );
            }
        }
    }
}
