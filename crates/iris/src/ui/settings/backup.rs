//! Portable configuration backup & restore card in Settings -> General -> Data & Backup.
//!
//! Exports and restores `settings.conf`, `keymap.json`, and optional `locations.json`
//! bookmarks via JSON files or clipboard while strictly excluding credentials,
//! plugin secrets/cookies, watch history, and queue data.

use std::io::Read as _;
use std::path::PathBuf;
use std::time::Instant;

use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, IntoElement, ParentElement, PathPromptOptions,
    PromptButton, PromptLevel, RenderOnce, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use iris_core::backup::{BackupError, BackupSelection, MAX_BACKUP_BYTES, prepare_v011_restore};
use iris_core::fs_util;
use iris_core::locale::UiLocale;

use super::super::WindowShell;
use super::super::kit::form::{checkbox, chip_button};
use super::super::kit::{ButtonSize, ButtonVariant, button, hstack, surface_card, vstack};
use super::super::state::settings_keys;
use super::super::strings::settings::{self as s_str, backup as s_bk};
use super::super::views::model_listener;
use crate::theme::ThemeTokens;

const CONFIRM_IMPORT_FILE_KEY: &str = "backup-import-file";
const CONFIRM_IMPORT_CLIPBOARD_KEY: &str = "backup-import-clipboard";

fn backup_selection(include_bookmarks: bool) -> BackupSelection {
    BackupSelection {
        bookmarks: include_bookmarks,
        ..BackupSelection::default()
    }
}

fn ensure_json_extension(path: PathBuf) -> PathBuf {
    let has_json = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("json"));
    if has_json {
        return path;
    }
    let mut os = path.into_os_string();
    os.push(".json");
    PathBuf::from(os)
}

fn read_bounded_file(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let mut buf = Vec::new();
    file.take((MAX_BACKUP_BYTES + 1) as u64)
        .read_to_end(&mut buf)?;
    Ok(buf)
}

impl WindowShell {
    fn backup_include_bookmarks(&self) -> bool {
        self.overlays.backup_include_bookmarks
    }

    fn apply_imported_backup(&mut self, bytes: &[u8], window: &mut Window, cx: &mut Context<Self>) {
        let sel = backup_selection(self.backup_include_bookmarks());
        self.restore_selected_backup(bytes, sel, window, cx);
    }

    fn restore_selected_backup(
        &mut self,
        bytes: &[u8],
        sel: BackupSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_privacy = self.settings().privacy_mode;
        match self
            .app
            .import_profile_bundle_bytes(bytes, sel, Instant::now())
        {
            Ok((outcome, plugin_out)) => {
                self.overlays.recording_shortcut = None;
                self.overlays.shortcut_conflict = None;
                if settings_keys::clear_font_drafts(&mut self.text_inputs) {
                    self.focus.focus(window);
                }
                self.apply_privacy_transition(was_privacy, cx);
                if !was_privacy && self.settings().privacy_mode {
                    crate::platform::clear_os_recent_documents();
                }
                self.apply_workbench_changes(outcome.workbench, Some(window), cx);
                self.apply_plugin_outcome(plugin_out, Some(window), cx);
                self.reconcile_plugin_presets(Some(window), cx);
                let wid = self.window_id;
                cx.defer(move |cx| {
                    super::super::window_manager::WindowManager::broadcast_store_sync(wid, cx);
                });
                let loc = self.ui_locale();
                self.show_toast(s_bk::restored_summary_toast(loc, &outcome.summary), cx);
            }
            Err(BackupError::InvalidJson) if sel.presets => {
                let loc = self.ui_locale();
                let converted = match prepare_v011_restore(bytes) {
                    Ok(candidate) => candidate,
                    Err(err) => {
                        self.show_error_toast(s_bk::backup_error_message(loc, &err), cx);
                        return;
                    }
                };
                // No file or clipboard re-read after consent. Only the explicit
                // second button authorizes writing the exact validated candidate.
                let reply = window.prompt(
                    PromptLevel::Warning,
                    s_bk::legacy_restore_title(loc),
                    Some(s_bk::legacy_restore_detail(loc, sel.bookmarks)),
                    &[
                        PromptButton::cancel(s_str::cancel_label(loc)),
                        PromptButton::new(s_bk::legacy_restore_button(loc)),
                    ],
                    cx,
                );
                cx.spawn_in(window, async move |this, cx| {
                    if let Ok(1) = reply.await {
                        let _ = this.update_in(cx, |this, window, cx| {
                            this.restore_selected_backup(
                                converted.as_bytes(),
                                BackupSelection {
                                    presets: false,
                                    ..sel
                                },
                                window,
                                cx,
                            );
                        });
                    }
                })
                .detach();
            }
            Err(err) => {
                if let BackupError::RollbackIncomplete(files) = &err {
                    // Propagate the write guards even though no imported values were applied.
                    super::super::window_manager::WindowManager::defer_workbench_sync(self, cx);
                    if files.contains(&"locations.json") {
                        let wid = self.window_id;
                        cx.defer(move |cx| {
                            super::super::window_manager::WindowManager::broadcast_store_sync(
                                wid, cx,
                            )
                        });
                    }
                    self.notify_ui(cx);
                }
                let loc = self.ui_locale();
                self.show_error_toast(s_bk::backup_error_message(loc, &err), cx);
            }
        }
    }

    fn prompt_export_backup_file(&mut self, cx: &mut Context<Self>) {
        let sel = backup_selection(self.backup_include_bookmarks());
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
        let rx = cx.prompt_for_new_path(&dir, Some("iris-profile-backup.json"));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(raw_path))) = rx.await else {
                return;
            };
            let dest = ensure_json_extension(raw_path);
            let res = cx
                .background_executor()
                .spawn(async move { fs_util::atomic_write(&dest, json.as_bytes()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let loc = this.ui_locale();
                match res {
                    Ok(()) => this.show_toast(s_bk::exported_file_toast(loc), cx),
                    Err(err) => {
                        log::warn!("saving config backup failed: {err}");
                        this.show_error_toast(s_bk::write_backup_file_failed(loc), cx);
                    }
                }
            });
        })
        .detach();
    }

    fn prompt_import_backup_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let loc = self.ui_locale();
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(s_bk::import_dialog_prompt(loc).into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let loaded = cx
                .background_executor()
                .spawn(async move { read_bounded_file(&path) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match loaded {
                Ok(bytes) => this.apply_imported_backup(&bytes, window, cx),
                Err(err) => {
                    log::warn!("reading config backup failed: {err}");
                    let loc = this.ui_locale();
                    this.show_error_toast(s_bk::read_backup_file_failed(loc), cx);
                }
            });
        })
        .detach();
    }
}

#[derive(IntoElement)]
struct BackupSection {
    model: Entity<WindowShell>,
    include_bookmarks: bool,
    loc: UiLocale,
    t: ThemeTokens,
}

impl RenderOnce for BackupSection {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            model,
            include_bookmarks,
            loc,
            t,
        } = self;
        let m = model.read(cx);
        let confirm_import_file = m.is_confirming(CONFIRM_IMPORT_FILE_KEY);
        let confirm_import_clipboard = m.is_confirming(CONFIRM_IMPORT_CLIPBOARD_KEY);

        let import_file_btn = button(
            "backup-import-file",
            if confirm_import_file {
                s_str::confirm_again(loc)
            } else {
                s_bk::import_file_btn(loc)
            },
            if confirm_import_file {
                ButtonVariant::Danger
            } else {
                ButtonVariant::Secondary
            },
            ButtonSize::Sm,
            t,
        )
        .on_click(model_listener(&model, |this, _, window, cx| {
            if !this.confirm_destructive(CONFIRM_IMPORT_FILE_KEY, cx) {
                return;
            }
            this.prompt_import_backup_file(window, cx);
        }));

        let import_clipboard_btn = button(
            "backup-import-clipboard",
            if confirm_import_clipboard {
                s_str::confirm_again(loc)
            } else {
                s_bk::import_clipboard_btn(loc)
            },
            if confirm_import_clipboard {
                ButtonVariant::Danger
            } else {
                ButtonVariant::Secondary
            },
            ButtonSize::Sm,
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
            this.apply_imported_backup(raw.as_bytes(), window, cx);
        }));

        surface_card(10., t)
            .p(px(12.))
            .child(
                vstack(2.)
                    .w_full()
                    .child(
                        div()
                            .text_size(t.text_md)
                            .text_color(t.text)
                            .child(s_bk::backup_section_title(loc)),
                    )
                    .child(
                        div()
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .child(s_bk::backup_section_hint(loc)),
                    ),
            )
            .child(checkbox(
                "backup-toggle-bookmarks",
                include_bookmarks,
                s_bk::include_bookmarks_label(loc),
                t,
                model_listener(&model, |this, _, _, cx| {
                    this.overlays.backup_include_bookmarks =
                        !this.overlays.backup_include_bookmarks;
                    this.notify_ui(cx);
                }),
            ))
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
                    .child(
                        chip_button("backup-copy-json", s_bk::copy_bundle_btn(loc), false, t)
                            .on_click(model_listener(&model, |this, _, _, cx| {
                                let sel = backup_selection(this.backup_include_bookmarks());
                                match this
                                    .app
                                    .export_profile_bundle_json(env!("CARGO_PKG_VERSION"), sel)
                                {
                                    Ok(json) => {
                                        cx.write_to_clipboard(ClipboardItem::new_string(json));
                                        let cur = this.ui_locale();
                                        this.show_toast(s_bk::copied_bundle_toast(cur), cx);
                                    }
                                    Err(err) => {
                                        let cur = this.ui_locale();
                                        this.show_error_toast(
                                            s_bk::backup_error_message(cur, &err),
                                            cx,
                                        );
                                    }
                                }
                            })),
                    )
                    .child(import_clipboard_btn),
            )
            .when(confirm_import_file || confirm_import_clipboard, |d| {
                d.child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.danger)
                        .child(s_bk::confirm_restore_warning(loc, include_bookmarks)),
                )
            })
    }
}

pub(super) fn render_backup_section(
    model: &Entity<WindowShell>,
    include_bookmarks: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    BackupSection {
        model: model.clone(),
        include_bookmarks,
        loc,
        t,
    }
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{backup_selection, ensure_json_extension};

    #[test]
    fn ensure_json_extension_appends_without_corrupting_dotted_filenames() {
        assert_eq!(
            ensure_json_extension(PathBuf::from("iris-backup-v0.0.13")),
            PathBuf::from("iris-backup-v0.0.13.json")
        );
        assert_eq!(
            ensure_json_extension(PathBuf::from("/tmp/my.profile.2026")),
            PathBuf::from("/tmp/my.profile.2026.json")
        );
        assert_eq!(
            ensure_json_extension(PathBuf::from("backup")),
            PathBuf::from("backup.json")
        );
        assert_eq!(
            ensure_json_extension(PathBuf::from("backup.json")),
            PathBuf::from("backup.json")
        );
        assert_eq!(
            ensure_json_extension(PathBuf::from("backup.JSON")),
            PathBuf::from("backup.JSON")
        );
    }

    #[test]
    fn backup_selection_honors_bookmarks_checkbox() {
        let without = backup_selection(false);
        assert!(without.settings && without.keymap && !without.bookmarks);
        let with = backup_selection(true);
        assert!(with.settings && with.keymap && with.bookmarks);
    }
}
