//! Portable configuration backup & restore card in Settings -> General -> Data & Backup.
//!
//! Exports and restores selected settings, shortcuts, presets and bookmarks
//! via JSON files or clipboard while strictly excluding credentials,
//! plugin secrets/cookies, watch history, and queue data.

use crate::ui::strings::feedback;
use std::io::Read as _;
use std::time::Instant;

use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, IntoElement, ParentElement, PathPromptOptions,
    RenderOnce, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_core::backup::{BackupError, BackupSelection, MAX_BACKUP_BYTES, write_backup_file};
use iris_core::locale::UiLocale;

use super::super::WindowShell;
use super::super::kit::copy::CopyButton;
use super::super::kit::form::{checkbox, chip_button};
use super::super::kit::{ButtonSize, hstack, surface_card, text_label, vstack};
use super::super::strings::settings::{self as s_str, backup as s_bk};
use super::super::views::model_listener;
use super::super::window_manager::{ProfileRequest, WindowManager};
use super::confirm_button;
use crate::platform::prompt_for_save_path;
use crate::theme::ThemeTokens;

const CONFIRM_IMPORT_FILE_KEY: &str = "backup-import-file";
const CONFIRM_IMPORT_CLIPBOARD_KEY: &str = "backup-import-clipboard";

fn read_bounded_file(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let mut buf = Vec::new();
    file.take((MAX_BACKUP_BYTES + 1) as u64)
        .read_to_end(&mut buf)?;
    Ok(buf)
}

impl WindowShell {
    /// Bypass only the system file picker in the disposable window harness.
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
            self.restore_selected_backup(&bytes, request, window, cx);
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
        request: ProfileRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sel) =
            WindowManager::profile_imports(cx).remaining(&request, self.app.workbench())
        else {
            return;
        };
        let was_privacy = self.settings().privacy_mode;
        match self.with_font_sync(|app| app.import_profile_bundle_bytes(bytes, sel, Instant::now()))
        {
            Ok((outcome, plugin_out)) => {
                WindowManager::profile_imports(cx).restored(
                    &request,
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
            // The file may contain only the sections a newer restore already replaced.
            Err(BackupError::EmptyBundle) if sel != request.selected => {}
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
                Ok(bytes) => this.restore_selected_backup(&bytes, request, window, cx),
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
}

#[derive(IntoElement)]
struct BackupSection {
    model: Entity<WindowShell>,
    loc: UiLocale,
    t: ThemeTokens,
}

impl RenderOnce for BackupSection {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { model, loc, t } = self;
        let m = model.read(cx);
        let selection = m.overlays.backup_selection;
        let confirm_import_file = m.is_confirming(CONFIRM_IMPORT_FILE_KEY);
        let confirm_import_clipboard = m.is_confirming(CONFIRM_IMPORT_CLIPBOARD_KEY);
        let option = |id: &'static str,
                      label: &'static str,
                      field: fn(&mut BackupSelection) -> &mut bool| {
            let mut remaining = selection;
            let checked = std::mem::take(field(&mut remaining));
            div().flex_1().min_w(px(0.)).child(checkbox(
                id,
                checked,
                label,
                t,
                (!remaining.any()).then(|| s_bk::keep_one_section(loc).into()),
                model_listener(&model, move |this, &next, _, cx| {
                    let mut selection = this.overlays.backup_selection;
                    *field(&mut selection) = next;
                    if selection.any() && selection != this.overlays.backup_selection {
                        this.overlays.backup_selection = selection;
                        this.overlays.clear_pending_confirm();
                        this.notify_ui(cx);
                    }
                }),
            ))
        };

        let import_file_btn = confirm_button(
            "backup-import-file",
            s_bk::import_file_btn(loc),
            confirm_import_file,
            ButtonSize::Sm,
            loc,
            t,
        )
        .on_click(model_listener(&model, |this, _, window, cx| {
            if !this.confirm_destructive(CONFIRM_IMPORT_FILE_KEY, cx) {
                return;
            }
            this.prompt_import_backup_file(window, cx);
        }));

        let import_clipboard_btn = confirm_button(
            "backup-import-clipboard",
            s_bk::import_clipboard_btn(loc),
            confirm_import_clipboard,
            ButtonSize::Sm,
            loc,
            t,
        )
        .on_click(model_listener(&model, |this, _, window, cx| {
            if !this.confirm_destructive(CONFIRM_IMPORT_CLIPBOARD_KEY, cx) {
                return;
            }
            let cur = this.ui_locale();
            let Some(raw) = cx.read_from_clipboard().and_then(|c| c.text()) else {
                this.show_error_toast(s_str::clipboard_no_text(cur), cx);
                return;
            };
            let request = WindowManager::profile_imports(cx)
                .begin(this.app.workbench(), this.overlays.backup_selection);
            this.restore_selected_backup(raw.as_bytes(), request, window, cx);
        }));

        surface_card(10., t)
            .p(px(12.))
            .child(
                vstack(2.)
                    .w_full()
                    .child(text_label(
                        s_bk::backup_section_title(loc),
                        t.text_md,
                        t.text,
                    ))
                    .child(text_label(
                        s_bk::backup_section_hint(loc),
                        t.text_xs,
                        t.text_faint,
                    )),
            )
            .child(
                hstack(8.)
                    .w_full()
                    .child(option(
                        "backup-toggle-settings",
                        s_bk::settings_label(loc),
                        |s| &mut s.settings,
                    ))
                    .child(option(
                        "backup-toggle-keymap",
                        s_bk::keymap_label(loc),
                        |s| &mut s.keymap,
                    )),
            )
            .child(
                hstack(8.)
                    .w_full()
                    .child(option(
                        "backup-toggle-presets",
                        s_bk::presets_label(loc),
                        |s| &mut s.presets,
                    ))
                    .child(option(
                        "backup-toggle-bookmarks",
                        s_bk::bookmarks_label(loc),
                        |s| &mut s.bookmarks,
                    )),
            )
            .when(m.app.workbench().is_presets_write_blocked(), |d| {
                d.child(text_label(
                    s_bk::presets_protected(loc),
                    t.text_xs,
                    t.danger,
                ))
            })
            .child(
                hstack(6.)
                    .w_full()
                    .flex_wrap()
                    .child(
                        chip_button("backup-export-file", s_bk::export_file_btn(loc), true, t)
                            .on_click(model_listener(&model, |this, _, _, cx| {
                                this.prompt_export_backup_file(cx);
                            })),
                    )
                    .child(import_file_btn)
                    .child(CopyButton::new(
                        "backup-copy-json",
                        s_bk::copy_bundle_btn(loc),
                        loc,
                        t,
                        &model,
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
                                    this.show_error_toast(
                                        s_bk::backup_error_message(this.ui_locale(), &err),
                                        cx,
                                    );
                                    false
                                }
                            }
                        },
                    ))
                    .child(import_clipboard_btn),
            )
            .when(confirm_import_file || confirm_import_clipboard, |d| {
                d.child(text_label(
                    s_bk::confirm_restore_warning(loc, selection),
                    t.text_xs,
                    t.danger,
                ))
            })
    }
}

pub(super) fn render_backup_section(
    model: &Entity<WindowShell>,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    BackupSection {
        model: model.clone(),
        loc,
        t,
    }
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{BackupSelection, UiLocale, s_bk};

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
                let warning = s_bk::confirm_restore_warning(locale, selection);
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
