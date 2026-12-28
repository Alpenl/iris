//! General preferences and the account, file, backup and history subpages.
use std::path::PathBuf;

use gpui::{
    AnyElement, App, Context, Div, Entity, IntoElement, ParentElement, Styled, div,
    prelude::FluentBuilder, px,
};
use iris_core::locale::{AppLocale, UiLocale};
use iris_core::logging;
use iris_core::settings::path as settings_path;

use super::super::WindowShell;
use super::super::kit::form::{segmented, setting_row, toggle};
use super::super::kit::{
    Button, ButtonSize, ButtonVariant, bordered_button, ellipsis_text, hbetween, hstack,
    text_label, vstack,
};
use super::super::state::{BuiltinDialog, GeneralView, PortableImportPromptMode};
use super::super::strings::settings::{self as s_str, backup as s_bk};
use super::super::views::model_listener;

use super::file_associations::render_file_associations_section;
use super::{Rows, Setting, SettingsTarget, confirm_button, subpage_link, wb_segmented_row};
use crate::platform::{IS_MACOS, reveal_in_file_manager_label};
use crate::theme::{ThemeFonts, ThemeTokens};

impl WindowShell {
    pub(in crate::ui) fn confirm_prune_missing(&mut self, cx: &mut Context<Self>) {
        if !self.confirm_destructive("prune-missing", cx) {
            return;
        }
        let result = self.app.prune_missing_local_records();
        if !matches!(result, Ok(0)) {
            let wid = self.window_id;
            cx.defer(move |cx| {
                super::super::window_manager::WindowManager::broadcast_store_sync(wid, cx);
            });
        }
        self.notify_ui(cx);
        let loc = self.ui_locale();
        match result {
            Ok(count) => self.show_toast(s_str::pruned_missing_toast(loc, count), cx),
            Err(_) => self.show_error_toast(s_str::prune_missing_failed(loc), cx),
        }
    }

    pub(in crate::ui) fn refresh_portable_import_probe(&mut self) {
        self.overlays.portable_import_probe = iris_core::portable_import::probe_manual_import();
    }

    pub(super) fn refresh_general_controls(&mut self, cx: &mut Context<Self>) {
        match self.overlays.general_view {
            GeneralView::Files => {
                self.overlays.file_association_status =
                    Some(crate::platform::file_association_status());
                self.refresh_thumbnails(cx);
            }
            GeneralView::Backup | GeneralView::BackupAdvanced => {
                self.refresh_portable_import_probe()
            }
            GeneralView::Account => {
                super::super::window_manager::WindowManager::account_action(
                    iris_app::account::Action::Restore,
                    cx,
                );
            }
            GeneralView::Basic | GeneralView::History => {}
        }
    }
}

fn language_section(
    model: &Entity<WindowShell>,
    locale_pref: AppLocale,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    let language = segmented(
        "set-locale",
        &[
            (s_str::locale_system_label(loc), AppLocale::System),
            (UiLocale::ZhHans.native_name(), AppLocale::ZhHans),
            (UiLocale::En.native_name(), AppLocale::En),
        ],
        locale_pref,
        t,
        model,
        |this, val, w, cx| {
            if let Some(wb) = this.app.set_locale(val) {
                this.apply_workbench_changes(wb, Some(w), cx);
                let active = this.ui_locale();
                this.show_toast(s_str::locale_switched_toast(active, val), cx);
            }
        },
    );
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let language = language.relative().child(super::settings_probe(model, 0));
    setting_row(s_str::LANGUAGE_ROW_TITLE, "", language, t).into_any_element()
}

fn startup_window_section(
    model: &Entity<WindowShell>,
    remember_window_size: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    wb_segmented_row(
        model,
        "set-win-startup",
        Setting::Startup.label(loc),
        &s_str::window_startup_options(loc),
        remember_window_size,
        t,
        |this, val| this.app.workbench_mut().set_remember_window_size(val),
    )
    .into_any_element()
}

fn clear_recent_button(
    model: &Entity<WindowShell>,
    id: &'static str,
    confirm_recent: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> impl IntoElement {
    confirm_button(
        id,
        s_str::clear_recent_and_taskbar_btn(loc),
        confirm_recent,
        ButtonSize::Md,
        loc,
        t,
    )
    .on_click(model_listener(model, |this, _, _, cx| {
        if this.confirm_destructive("clear-recent", cx) {
            this.clear_recent_and_os_history(cx);
        }
    }))
}

fn reveal_path_row(
    btn_id: &'static str,
    title: &'static str,
    target: Option<PathBuf>,
    flush_logs: bool,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    let display_path = target
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| s_str::unknown_value(loc).into());
    let mono = ThemeFonts::of(cx).mono;
    vstack(4.)
        .w_full()
        .child(
            hbetween(8.)
                .w_full()
                .flex_wrap()
                .gap_y(px(6.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(140.))
                        .text_size(t.text_md)
                        .text_color(t.text)
                        .child(title),
                )
                .when_some(target, |d, p| {
                    d.child(
                        bordered_button(btn_id, reveal_in_file_manager_label(loc), false, t)
                            .on_click(move |_, _, cx| {
                                if flush_logs {
                                    logging::flush();
                                }
                                if p.exists() {
                                    cx.reveal_path(&p);
                                } else if let Some(parent) = p.parent() {
                                    let _ = std::fs::create_dir_all(parent);
                                    cx.reveal_path(parent);
                                }
                            }),
                    )
                }),
        )
        .child(
            hstack(0.).w_full().child(
                ellipsis_text(display_path)
                    .flex_1()
                    .font_family(mono)
                    .text_size(t.text_xs)
                    .text_color(t.text_faint),
            ),
        )
}

pub(super) fn log_rows(rows: &mut Rows, loc: UiLocale, t: ThemeTokens, cx: &App) {
    let log_files = [
        (
            Setting::Log,
            "reveal-log",
            s_str::runtime_log_title(loc),
            logging::log_path(),
            logging::log_write_status(),
        ),
        (
            Setting::Events,
            "reveal-events-log",
            s_str::events_log_title(loc),
            logging::events_log_path(),
            logging::events_log_write_status(),
        ),
    ];

    for (item, id, title, path, status) in log_files {
        let row = reveal_path_row(id, title, path, true, loc, t, cx);
        rows.push(
            item,
            row.when_some(s_str::log_write_notice(loc, status), |row, message| {
                let active = status.is_none_or(|s| s.last_write_failed);
                row.child(text_label(
                    message,
                    t.text_xs,
                    if active { t.danger } else { t.text_faint },
                ))
            }),
        );
    }
}

fn history(rows: &mut Rows, model: &Entity<WindowShell>, loc: UiLocale, t: ThemeTokens, cx: &App) {
    let m = model.read(cx);
    let confirm_prune = m.is_confirming("prune-missing");
    let confirm_recent = m.is_confirming("clear-recent");
    let confirm_progress = m.is_confirming("clear-progress");
    let prune_missing = confirm_button(
        "prune-missing-btn",
        s_str::prune_missing_btn(loc),
        confirm_prune,
        ButtonSize::Md,
        loc,
        t,
    )
    .on_click(model_listener(model, |this, _, _, cx| {
        this.confirm_prune_missing(cx);
    }));
    let clear_recent = clear_recent_button(model, "clear-recent-btn", confirm_recent, loc, t);
    let clear_progress = confirm_button(
        "clear-progress",
        s_str::clear_progress_btn(loc),
        confirm_progress,
        ButtonSize::Md,
        loc,
        t,
    )
    .on_click(model_listener(model, |this, _, _, cx| {
        if this.confirm_destructive("clear-progress", cx) {
            let n = match this.app.catalog_mut().clear_progress() {
                Ok(n) => n,
                Err(err) => {
                    log::warn!("clearing playback progress failed: {err}");
                    this.show_toast(s_str::clear_progress_failed(this.ui_locale()), cx);
                    return;
                }
            };
            if n > 0 {
                let wid = this.window_id;
                cx.defer(move |cx| {
                    super::super::window_manager::WindowManager::broadcast_store_sync(wid, cx);
                });
            }
            let cur = this.ui_locale();
            this.notify_ui(cx);
            this.show_toast(s_str::cleared_progress_toast(cur, n), cx);
        }
    }));

    let (rec_t, rec_h) = s_str::recent_history_copy(loc);
    let (prog_t, prog_h) = s_str::progress_history_copy(loc);
    rows.push(
        Setting::Recent,
        setting_row(
            rec_t,
            rec_h,
            hstack(6.)
                .flex_wrap()
                .child(prune_missing)
                .child(clear_recent),
            t,
        ),
    );
    rows.push(
        Setting::Progress,
        setting_row(prog_t, prog_h, clear_progress, t),
    );
    rows.push(
        Setting::Data,
        reveal_path_row(
            "reveal-cfg",
            s_str::config_dir_title(loc),
            settings_path().and_then(|p| p.parent().map(std::path::Path::to_owned)),
            false,
            loc,
            t,
            cx,
        ),
    );
}

fn portable(model: &Entity<WindowShell>, loc: UiLocale, t: ThemeTokens, cx: &App) -> Div {
    let m = model.read(cx);
    let is_portable = iris_base::fs_util::is_portable_mode();
    let portable_import_probe = m.overlays.portable_import_probe.as_ref();
    let has_deferred_save = m.app.workbench().has_deferred_save();
    let portable_import_row = is_portable
        .then_some(portable_import_probe)
        .flatten()
        .map(|probe| {
            let import_btn = Button::text(
                "portable-import-system-btn",
                s_bk::portable_import_manual_btn(loc),
                ButtonVariant::Secondary,
                ButtonSize::Md,
                t,
            )
            .on_click(model_listener(model, |this, _, window, cx| {
                this.refresh_portable_import_probe();
                if let Some(mut candidate) = this.overlays.portable_import_probe.clone() {
                    candidate.target_has_existing_data |= this.app.workbench().has_deferred_save();
                    this.open_builtin_dialog(
                        BuiltinDialog::PortableConfigImport {
                            mode: PortableImportPromptMode::SettingsManual,
                            candidate,
                        },
                        window,
                        cx,
                    );
                } else {
                    let cur = this.ui_locale();
                    this.show_toast(s_bk::portable_import_none_found_toast(cur), cx);
                    this.notify_ui(cx);
                }
            }));
            setting_row(
                s_bk::portable_import_manual_title(loc),
                s_bk::portable_import_settings_hint(
                    loc,
                    probe.target_has_existing_data || has_deferred_save,
                ),
                import_btn,
                t,
            )
        });

    vstack(8.)
        .w_full()
        .child(setting_row(
            s_str::portable_mode_badge(loc),
            s_str::portable_mode_hint(loc, is_portable, IS_MACOS),
            div(),
            t,
        ))
        .children(portable_import_row)
}

pub(super) fn settings_general(
    rows: &mut Rows,
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let s = m.settings();
    let view = m.overlays.general_view;
    if view != GeneralView::Basic {
        rows.back(model, m.settings_target(), loc, t);
    }
    match view {
        GeneralView::Basic => {
            rows.push(Setting::Language, language_section(model, s.locale, loc, t));
            rows.push(
                Setting::Startup,
                startup_window_section(model, s.remember_window_size, loc, t),
            );
            rows.push(
                Setting::AutoUpdate,
                super::updates::policy(model, s.auto_update, loc, t),
            );
            let (title, hint) = s_str::privacy_mode_copy(loc);
            rows.push(
                Setting::Privacy,
                setting_row(
                    title,
                    hint,
                    toggle(
                        "set-privacy-mode",
                        s.privacy_mode,
                        t,
                        None,
                        model_listener(model, |this, &next, w, cx| {
                            this.set_privacy_mode(next, Some(w), cx)
                        }),
                    ),
                    t,
                ),
            );
            super::account::preferences(rows, model, t, cx);
            for view in [
                GeneralView::Account,
                GeneralView::Files,
                GeneralView::Backup,
                GeneralView::History,
            ] {
                rows.plain(subpage_link(model, SettingsTarget::General(view), loc, t));
            }
        }
        GeneralView::Account => rows.push(Setting::Account, super::account::render(model, t, cx)),
        GeneralView::Files => render_file_associations_section(
            rows,
            model,
            m.overlays.file_association_status.as_ref(),
            m.overlays.thumbnail_status,
            loc,
            t,
            cx,
        ),
        GeneralView::History => history(rows, model, loc, t, cx),
        GeneralView::Backup | GeneralView::BackupAdvanced => {
            rows.push(
                Setting::Backup,
                super::backup::render_backup_section(model, loc, t, cx),
            );
            if rows.disclosure(
                model,
                SettingsTarget::General(GeneralView::BackupAdvanced),
                &[false; 3],
                t,
                cx,
            ) {
                super::backup::clipboard_actions(rows, model, loc, t, cx);
                rows.push(Setting::Portable, portable(model, loc, t, cx));
            }
        }
    }
}
