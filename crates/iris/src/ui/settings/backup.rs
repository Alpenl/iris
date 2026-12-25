//! Portable configuration backup & restore card in Settings -> General -> Data & Backup.
//!
//! Exports and restores selected settings, shortcuts, presets and bookmarks
//! via JSON files or clipboard while strictly excluding credentials,
//! plugin secrets/cookies, watch history, and queue data.

use std::io::Read as _;
use std::path::PathBuf;
use std::time::Instant;

use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, IntoElement, ParentElement, PathPromptOptions,
    RenderOnce, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_core::backup::{BackupError, BackupSelection, MAX_BACKUP_BYTES};
use iris_core::fs_util;
use iris_core::locale::UiLocale;

use super::super::WindowShell;
use super::super::kit::copy::CopyButton;
use super::super::kit::form::{checkbox, chip_button};
use super::super::kit::{Button, ButtonSize, ButtonVariant, hstack, surface_card, vstack};
use super::super::state::settings_keys;
use super::super::strings::settings::{self as s_str, backup as s_bk};
use super::super::views::model_listener;
use crate::theme::ThemeTokens;

const CONFIRM_IMPORT_FILE_KEY: &str = "backup-import-file";
const CONFIRM_IMPORT_CLIPBOARD_KEY: &str = "backup-import-clipboard";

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
                settings_keys::clear_font_drafts(&mut self.text_inputs);
                self.reconcile_input_focus(window, cx);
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
            Err(err) => {
                if matches!(
                    err,
                    BackupError::RollbackIncomplete(_) | BackupError::WriteBlocked(_)
                ) {
                    // Propagate the write guards even though no imported values were applied.
                    super::super::window_manager::WindowManager::defer_workbench_sync(self, cx);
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
        let rx = cx.prompt_for_new_path(&dir, Some("iris-profile-backup.json"));
        cx.spawn(async move |this, cx| {
            let raw_path = match super::super::await_save_dialog(&dir, rx, || {
                Some(cx.update(|cx| {
                    cx.prompt_for_new_path(
                        std::path::Path::new(""),
                        Some("iris-profile-backup.json"),
                    )
                }))
            })
            .await
            {
                Ok(Some(raw_path)) => raw_path,
                Ok(None) => return,
                Err(_) => {
                    let _ = this.update(cx, |this, cx| {
                        let loc = this.ui_locale();
                        this.show_error_toast(s_bk::open_save_dialog_failed(loc), cx);
                    });
                    return;
                }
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
        let selection = self.overlays.backup_selection;
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(s_bk::import_dialog_prompt(loc).into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let paths = match rx.await {
                Ok(Ok(Some(paths))) => paths,
                Ok(Ok(None)) => return,
                Ok(Err(err)) => {
                    log::warn!("opening backup file picker failed: {err:#}");
                    let _ = this.update(cx, |this, cx| {
                        let loc = this.ui_locale();
                        this.show_error_toast(s_bk::open_import_dialog_failed(loc), cx);
                    });
                    return;
                }
                Err(_) => {
                    log::warn!("backup file picker channel closed");
                    let _ = this.update(cx, |this, cx| {
                        let loc = this.ui_locale();
                        this.show_error_toast(s_bk::open_import_dialog_failed(loc), cx);
                    });
                    return;
                }
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let loaded = cx
                .background_executor()
                .spawn(async move { read_bounded_file(&path) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match loaded {
                Ok(bytes) => this.restore_selected_backup(&bytes, selection, window, cx),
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

        let import_file_btn = Button::text(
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

        let import_clipboard_btn = Button::text(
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
            this.restore_selected_backup(
                raw.as_bytes(),
                this.overlays.backup_selection,
                window,
                cx,
            );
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
                d.child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.danger)
                        .child(s_bk::presets_protected(loc)),
                )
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
                d.child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.danger)
                        .child(s_bk::confirm_restore_warning(loc, selection)),
                )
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
    use std::path::PathBuf;

    use super::{BackupSelection, UiLocale, ensure_json_extension, s_bk};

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
