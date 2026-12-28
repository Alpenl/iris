//! General settings tab with account and diagnostics alongside
//! `Basic` (UI language, startup window state, privacy mode, file associations) and
//! `Data & Backup` (portable config backup & restore, config/log paths, history cleanup).

use std::path::PathBuf;

use gpui::{
    AnyElement, App, Context, Div, Entity, IntoElement, ParentElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use iris_core::locale::{AppLocale, UiLocale};
use iris_core::logging;
use iris_core::settings::path as settings_path;

use super::super::WindowShell;
use super::super::kit::form::{segmented, setting_row};
use super::super::kit::{
    Button, ButtonSize, ButtonVariant, badge_pill, bordered_button, ellipsis_text, hbetween,
    hstack, section_label, text_label, vstack,
};
use super::super::state::{BuiltinDialog, GeneralView, PortableImportPromptMode};
use super::super::strings::settings::{self as s_str, backup as s_bk};
use super::super::views::model_listener;
use super::backup::render_backup_section;
use super::file_associations::render_file_associations_section;
use super::{confirm_button, wb_segmented_row};
use crate::platform::{IS_MACOS, reveal_in_file_manager_label};
use crate::theme::{ThemeFonts, ThemeTokens};

const VIEWS: [GeneralView; 3] = [
    GeneralView::Basic,
    GeneralView::Account,
    GeneralView::DataBackup,
];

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
            GeneralView::Basic => {
                self.overlays.file_association_status =
                    Some(crate::platform::file_association_status());
                self.refresh_thumbnails(cx);
            }
            GeneralView::DataBackup => self.refresh_portable_import_probe(),
            GeneralView::Account => {}
        }
    }

    pub(super) fn show_general_view(
        &mut self,
        view: GeneralView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlays.general_view = view;
        self.refresh_general_controls(cx);
        if view == GeneralView::Account {
            super::super::window_manager::WindowManager::account_action(
                iris_app::account::Action::Restore,
                cx,
            );
        }
        self.switch_settings_sub_view(window, cx);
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
    setting_row(
        s_str::LANGUAGE_ROW_TITLE,
        s_str::language_row_desc(loc, IS_MACOS),
        language,
        t,
    )
    .into_any_element()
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
        s_str::window_startup_copy(loc),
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

fn privacy_mode_section(
    model: &Entity<WindowShell>,
    privacy_mode: bool,
    confirm_recent: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    let clear_btn = clear_recent_button(model, "privacy-clear-recent-btn", confirm_recent, loc, t);
    let (priv_t, priv_h) = s_str::privacy_mode_copy(loc);

    vstack(8.)
        .w_full()
        .child(setting_row(
            priv_t,
            priv_h,
            segmented(
                "set-privacy-mode",
                &s_str::privacy_mode_options(loc),
                privacy_mode,
                t,
                model,
                |this, val, w, cx| {
                    this.set_privacy_mode(val, Some(w), cx);
                },
            ),
            t,
        ))
        .child(hstack(6.).w_full().justify_end().child(clear_btn))
        .into_any_element()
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

fn data_section(
    model: &Entity<WindowShell>,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let m = model.read(cx);
    let confirm_prune = m.is_confirming("prune-missing");
    let confirm_recent = m.is_confirming("clear-recent");
    let confirm_progress = m.is_confirming("clear-progress");
    let portable_import_probe = m.overlays.portable_import_probe.as_ref();
    let has_deferred_save = m.app.workbench().has_deferred_save();
    let log_files = [
        (
            "reveal-log",
            s_str::runtime_log_title(loc),
            logging::log_path(),
            logging::log_write_status(),
        ),
        (
            "reveal-events-log",
            s_str::events_log_title(loc),
            logging::events_log_path(),
            logging::events_log_write_status(),
        ),
    ];

    let log_rows = log_files
        .into_iter()
        .filter_map(|(id, title, path, status)| {
            let path = path?;
            let row = reveal_path_row(id, title, Some(path), true, loc, t, cx);
            let notice = s_str::log_write_notice(loc, status);
            Some(row.when_some(notice, |row, message| {
                let active = status.is_none_or(|s| s.last_write_failed);
                row.child(text_label(
                    message,
                    t.text_xs,
                    if active { t.danger } else { t.text_faint },
                ))
            }))
        });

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

    let is_portable = iris_base::fs_util::is_portable_mode();
    let cfg_row = reveal_path_row(
        "reveal-cfg",
        s_str::config_dir_title(loc),
        settings_path(),
        false,
        loc,
        t,
        cx,
    )
    .child(
        hstack(6.)
            .flex_wrap()
            .when(is_portable, |d| {
                d.child(badge_pill(s_str::portable_mode_badge(loc), true, t, cx))
            })
            .child(text_label(
                s_str::portable_mode_hint(loc, is_portable, IS_MACOS),
                t.text_xs,
                if is_portable { t.accent } else { t.text_faint },
            )),
    );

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

    vstack(14.)
        .w_full()
        .child(
            vstack(10.)
                .w_full()
                .pb(px(12.))
                .border_b_1()
                .border_color(t.line)
                .child(section_label(s_str::config_paths_section_label(loc), t))
                .child(cfg_row)
                .children(portable_import_row)
                .children(log_rows),
        )
        .child({
            let (rec_t, rec_h) = s_str::recent_history_copy(loc);
            let (prog_t, prog_h) = s_str::progress_history_copy(loc);
            vstack(10.)
                .w_full()
                .child(section_label(s_str::history_cleanup_section_label(loc), t))
                .child(setting_row(
                    rec_t,
                    rec_h,
                    hstack(6.)
                        .flex_wrap()
                        .child(prune_missing)
                        .child(clear_recent),
                    t,
                ))
                .child(setting_row(prog_t, prog_h, clear_progress, t))
        })
        .into_any_element()
}

pub(super) fn settings_general(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let s = m.settings();
    let view = m.overlays.general_view;
    let page = match view {
        GeneralView::Basic => vstack(14.)
            .w_full()
            .child(language_section(model, s.locale, loc, t))
            .child(startup_window_section(
                model,
                s.remember_window_size,
                loc,
                t,
            ))
            .child(privacy_mode_section(
                model,
                s.privacy_mode,
                m.is_confirming("clear-recent"),
                loc,
                t,
            ))
            .child(render_file_associations_section(
                model,
                m.overlays.file_association_status.as_ref(),
                m.overlays.thumbnail_status,
                loc,
                t,
                cx,
            ))
            .into_any_element(),
        GeneralView::Account => super::account::render(model, t, cx),
        GeneralView::DataBackup => vstack(14.)
            .w_full()
            .child(render_backup_section(model, loc, t))
            .child(data_section(model, loc, t, cx))
            .into_any_element(),
    };

    vstack(14.)
        .w_full()
        .child(super::render_sub_view_tabs(
            model,
            super::SubViewTabStrip {
                id_prefix: "general-view",
                views: &VIEWS,
                current: view,
                view_ix: |v| v as usize,
                on_select: WindowShell::show_general_view,
            },
            |v| s_str::general_view_label(loc, v),
            |_| None,
            t,
            cx,
        ))
        .child(page)
}
