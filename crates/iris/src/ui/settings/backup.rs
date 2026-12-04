//! Portable configuration backup & restore card in Settings -> General.
//!
//! Exports and restores `settings.conf`, `keymap.json`, and optional `locations.json`
//! bookmarks via JSON files or clipboard while strictly excluding credentials,
//! plugin secrets/cookies, watch history, and queue data.

use std::io::Read as _;
use std::path::PathBuf;
use std::time::Instant;

use gpui::{
    AnyElement, ClipboardItem, Context, Entity, IntoElement, ParentElement, PathPromptOptions,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use iris_core::backup::{BackupSelection, MAX_BACKUP_BYTES};
use iris_core::fs_util;
use iris_core::locale::UiLocale;

use super::super::WindowShell;
use super::super::kit::form::chip_button;
use super::super::kit::{hbetween, hstack, surface_card, vstack};
use super::super::strings::settings::{self as s_str, backup as s_bk};
use super::super::views::model_listener;
use crate::theme::ThemeTokens;

const BOOKMARKS_TOGGLE_KEY: &str = "settings:backup-bookmarks";

fn export_selection(include_bookmarks: bool) -> BackupSelection {
    BackupSelection {
        bookmarks: include_bookmarks,
        ..BackupSelection::default()
    }
}

fn ensure_json_extension(mut path: PathBuf) -> PathBuf {
    let has_json = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("json"));
    if !has_json {
        path.set_extension("json");
    }
    path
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
        self.form_value(BOOKMARKS_TOGGLE_KEY) == "1"
    }

    fn apply_imported_backup(&mut self, bytes: &[u8], window: &mut Window, cx: &mut Context<Self>) {
        match self
            .app
            .import_profile_bundle_bytes(bytes, BackupSelection::all(), Instant::now())
        {
            Ok((outcome, plugin_out)) => {
                self.overlays.recording_shortcut = None;
                self.overlays.shortcut_conflict = None;
                self.apply_workbench_changes(outcome.workbench, Some(window), cx);
                self.apply_plugin_outcome(plugin_out, Some(window), cx);
                let loc = self.ui_locale();
                self.show_toast(s_bk::restored_summary_toast(loc, &outcome.summary), cx);
            }
            Err(err) => {
                let loc = self.ui_locale();
                self.show_error_toast(s_bk::backup_error_message(loc, &err), cx);
            }
        }
    }

    fn prompt_export_backup_file(&mut self, cx: &mut Context<Self>) {
        let sel = export_selection(self.backup_include_bookmarks());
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

pub(super) fn render_backup_section(
    model: &Entity<WindowShell>,
    include_bookmarks: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    surface_card(10., t)
        .p(px(12.))
        .child(
            hbetween(8.)
                .w_full()
                .flex_wrap()
                .gap_y(px(6.))
                .child(
                    vstack(2.)
                        .flex_1()
                        .min_w(px(160.))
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
                    chip_button(
                        "backup-toggle-bookmarks",
                        s_bk::include_bookmarks_label(loc),
                        include_bookmarks,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, _, cx| {
                        let next = if this.backup_include_bookmarks() {
                            ""
                        } else {
                            "1"
                        };
                        this.set_form_value(BOOKMARKS_TOGGLE_KEY, next);
                        this.notify_ui(cx);
                    })),
                ),
        )
        .child(
            hstack(6.)
                .w_full()
                .flex_wrap()
                .child(
                    chip_button("backup-export-file", s_bk::export_file_btn(loc), true, t)
                        .on_click(model_listener(model, |this, _, _, cx| {
                            this.prompt_export_backup_file(cx);
                        })),
                )
                .child(
                    chip_button("backup-import-file", s_bk::import_file_btn(loc), false, t)
                        .on_click(model_listener(model, |this, _, window, cx| {
                            this.prompt_import_backup_file(window, cx);
                        })),
                )
                .child(
                    chip_button("backup-copy-json", s_bk::copy_bundle_btn(loc), false, t).on_click(
                        model_listener(model, |this, _, _, cx| {
                            let sel = export_selection(this.backup_include_bookmarks());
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
                        }),
                    ),
                )
                .child(
                    chip_button(
                        "backup-import-clipboard",
                        s_bk::import_clipboard_btn(loc),
                        false,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, window, cx| {
                        let cur = this.ui_locale();
                        let Some(raw) = cx.read_from_clipboard().and_then(|c| c.text()) else {
                            this.show_error_toast(s_str::clipboard_no_text(cur), cx);
                            return;
                        };
                        this.apply_imported_backup(raw.as_bytes(), window, cx);
                    })),
                ),
        )
        .into_any_element()
}
