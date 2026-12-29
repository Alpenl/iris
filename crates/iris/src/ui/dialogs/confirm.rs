//! Host confirmations. Only an explicit response from the rendered session
//! may commit. Escape, a stale button and ordinary form submission never do.
use std::{cell::Cell, rc::Rc};

use futures::channel::oneshot;

use gpui::{
    AnyElement, Context, IntoElement, ParentElement, SharedString, Styled, Window,
    prelude::FluentBuilder, px,
};
use iris_core::{
    backup::{BackupError, BackupSelection},
    keymap::Keymap,
    locale::UiLocale,
    preset::WorkspacePreset,
};
use iris_plugin_host::SafeModePluginRecord;

use super::DialogCx;
use crate::ui::{
    WindowShell,
    kit::{
        form::{setting_row, toggle},
        modal::ModalCallback,
        text_label, vstack,
    },
    settings::dependency_warnings,
    state::{
        ActiveOverlayLayer, BrowsePage, BuiltinDialog, GeneralView, SettingsTab,
        confirm::{Confirmation, DestructiveAction, HistoryOrigin, UninstallTarget},
    },
    strings::settings::{self as s, backup as s_bk, workspace as ws},
    views::model_listener,
    window_manager::{ProfileRequest, WindowManager},
};

impl HistoryOrigin {
    fn current(&self, shell: &WindowShell) -> bool {
        match *self {
            Self::Home(epoch) => shell.home_history_visible(epoch),
            Self::Sidebar(epoch) => {
                shell.app.privacy_epoch() == epoch
                    && !shell.settings().privacy_mode
                    && shell.effective_browse_page() == BrowsePage::Home
            }
            Self::Settings(epoch) => {
                shell.app.privacy_epoch() == epoch
                    && shell.overlays.settings_open
                    && shell.overlays.settings_tab == SettingsTab::General
                    && shell.overlays.general_view == GeneralView::History
            }
        }
    }
}

impl UninstallTarget {
    fn name(&self) -> &str {
        match self {
            Self::Installed { name, .. } => name,
            Self::SafeMode(record) => record.name.as_deref().unwrap_or(&record.plugin_id),
        }
    }

    fn current(&self, shell: &WindowShell) -> bool {
        match self {
            Self::Installed { installation, name } => {
                !shell.app.is_safe_mode() && shell.can_uninstall_plugin(installation, name)
            }
            Self::SafeMode(expected) => {
                shell.app.is_safe_mode()
                    && safe_target_current(expected, &shell.plugins().safe_mode_inventory().plugins)
            }
        }
    }

    pub(in crate::ui) fn safe_mode_removable(expected: &SafeModePluginRecord) -> bool {
        !expected.bundled
            && expected.record_error.is_none()
            && expected
                .installation_id
                .as_ref()
                .is_some_and(|id| !id.is_empty())
    }
}

fn safe_target_current(expected: &SafeModePluginRecord, records: &[SafeModePluginRecord]) -> bool {
    UninstallTarget::safe_mode_removable(expected) && records.contains(expected)
}

impl DestructiveAction {
    fn current(&self, shell: &WindowShell) -> bool {
        match self {
            Self::ClearRecent { origin, recent } => {
                origin.current(shell) && shell.catalog().store().recent() == recent.as_slice()
            }
            Self::ClearDiagnostics(target) => {
                shell.overlays.plugin_detail.as_ref() == Some(&target.plugin_id)
                    && shell.is_plugin_diagnostics_open(&target.plugin_id)
                    && target.current(shell.plugins().list()).is_some()
            }
            Self::ClearProgress(origin) | Self::PruneMissing(origin) => origin.current(shell),
            Self::DeletePreset(expected) => {
                preset_current(expected, shell.app.workbench().presets().get(&expected.id))
            }
            Self::ResetShortcuts(expected) => shortcuts_current(expected, shell.keymap()),
            Self::RestoreBackup { .. } => shell.backup_view_open(),
        }
    }

    fn labels(&self, loc: UiLocale) -> (SharedString, String, &'static str) {
        match self {
            Self::ClearRecent { .. } => (
                loc.pick("清空最近播放", "Clear recent items").into(),
                loc.pick(
                    "系统菜单里的最近项目也会清掉。收藏和播放进度还在。",
                    "This also clears Iris’s recent items in the system menu. Favorites and playback progress are kept.",
                ).into(),
                loc.pick("清空", "Clear"),
            ),
            Self::ClearDiagnostics(target) => (
                ws::diag_clear_btn(loc).into(),
                match loc {
                    UiLocale::ZhHans => format!("将清空 {} 的诊断日志和最近一次错误。清空后不能恢复。", target.plugin_id),
                    UiLocale::En => format!("The diagnostic logs and last error for {} will be permanently cleared.",target.plugin_id),
                },
                loc.pick("清空","Clear"),
            ),
            Self::ClearProgress(_) => (
                loc.pick("清除所有播放进度", "Clear all playback progress").into(),
                loc.pick("每部影片都会从头开始放，不能恢复。", "Every video will start from the beginning. This cannot be undone.").into(),
                s::clear_label(loc),
            ),
            Self::PruneMissing(_) => (
                loc.pick("清理找不到的文件", "Remove missing files from history").into(),
                loc.pick(
                    "会删掉这些文件的收藏、进度和最近播放，不能恢复。没插上的硬盘也算找不到。",
                    "This permanently removes favorites, progress and recent entries for missing files. Files on disconnected drives can count as missing.",
                ).into(),
                loc.pick("清理", "Remove"),
            ),
            Self::DeletePreset(preset) => (
                match loc {
                    UiLocale::ZhHans => format!("删除预设「{}」", preset.name),
                    UiLocale::En => format!("Delete preset “{}”", preset.name),
                }.into(),
                loc.pick("删掉后不能恢复。", "This preset cannot be recovered.").into(),
                crate::ui::strings::presets::delete_btn(loc),
            ),
            Self::ResetShortcuts(keymap) => (
                loc.pick("快捷键全部恢复默认", "Reset all shortcuts to defaults").into(),
                ws::reset_shortcuts_warning(loc, keymap.custom_target_count()),
                loc.pick("恢复默认", "Reset"),
            ),
            Self::RestoreBackup { present, shortcut_count, .. } => (
                loc.pick("用备份覆盖当前数据", "Replace current data from backup").into(),
                s_bk::confirm_restore_warning(loc, *present, *shortcut_count),
                loc.pick("导入", "Import"),
            ),
        }
    }
}

fn preset_current(expected: &WorkspacePreset, current: Option<&WorkspacePreset>) -> bool {
    expected.is_custom() && current == Some(expected)
}

fn shortcuts_current(expected: &Keymap, current: &Keymap) -> bool {
    expected.has_overrides() && expected == current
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

enum Answer<'a> {
    Cancelled,
    Execute(&'a DestructiveAction),
    Uninstall {
        target: &'a UninstallTarget,
        keep_data: bool,
    },
}

impl BuiltinDialog {
    fn uninstall(target: UninstallTarget) -> Self {
        Self::ConfirmUninstallPlugin {
            target: Confirmation(Rc::new(target)),
            keep_data: true,
        }
    }

    pub(super) fn is_confirmation(&self) -> bool {
        matches!(
            self,
            Self::ConfirmDestructive(_) | Self::ConfirmUninstallPlugin { .. }
        )
    }

    // Compare the rendered session and choice with the owning window's live dialog.
    fn answer(&self, current: Option<&Self>, accept: bool) -> Option<Answer<'_>> {
        if current != Some(self) {
            return None;
        }
        let answer = match self {
            Self::ConfirmDestructive(action) => Answer::Execute(&action.0),
            Self::ConfirmUninstallPlugin { target, keep_data } => Answer::Uninstall {
                target: &target.0,
                keep_data: *keep_data,
            },
            _ => return None,
        };
        Some(if accept { answer } else { Answer::Cancelled })
    }

    pub(super) fn confirmation_callback(&self, accept: bool) -> ModalCallback<WindowShell> {
        let displayed = self.clone();
        Rc::new(move |shell, w, cx| {
            if !shell.is_settings_window(w)
                && shell.top_overlay_layer() != Some(ActiveOverlayLayer::BuiltinDialog)
            {
                return;
            }
            let Some(answer) = displayed.answer(shell.builtin_dialog_for(w), accept) else {
                return;
            };
            // Consume this session before an action can open another dialog.
            shell.dismiss_builtin_dialog_only(w, cx);
            match answer {
                Answer::Cancelled => {}
                Answer::Execute(action) => shell.apply_confirmed(action, w, cx),
                Answer::Uninstall { target, keep_data } => {
                    shell.apply_uninstall(target, keep_data, cx)
                }
            }
        })
    }
}

impl WindowShell {
    pub(in crate::ui) fn confirm_action(
        &mut self,
        action: DestructiveAction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if action.current(self) {
            self.open_builtin_dialog(
                BuiltinDialog::ConfirmDestructive(Confirmation(Rc::new(action))),
                w,
                cx,
            );
        }
    }

    pub(in crate::ui) fn confirm_clear_recent(
        &mut self,
        origin: HistoryOrigin,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.confirm_action(
            DestructiveAction::ClearRecent {
                origin,
                recent: self.catalog().store().recent().to_vec(),
            },
            w,
            cx,
        );
    }

    pub(in crate::ui) fn confirm_uninstall(
        &mut self,
        target: UninstallTarget,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if target.current(self) {
            self.open_builtin_dialog(BuiltinDialog::uninstall(target), w, cx);
        }
    }

    fn backup_view_open(&self) -> bool {
        self.overlays.settings_open
            && self.overlays.settings_tab == SettingsTab::General
            && matches!(
                self.overlays.general_view,
                GeneralView::Backup | GeneralView::BackupAdvanced
            )
    }

    // Confirm the actual validated sections, after the file picker. Keep these
    // exact bytes and the original request across the asynchronous prompt.
    pub(in crate::ui) fn confirm_backup(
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
        // Keep the original import request and the inspected bytes together until
        // the owning dialog accepts. Dropping the dialog cancels this import.
        let shortcuts = present.keymap.then(|| self.keymap().clone());
        let (tx, confirmed) = oneshot::channel();
        self.confirm_action(
            DestructiveAction::RestoreBackup {
                present,
                shortcut_count: shortcuts.as_ref().map_or(0, Keymap::custom_target_count),
                confirmed: Cell::new(Some(tx)),
            },
            window,
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if confirmed.await.is_err() {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if !this.is_settings_window(window)
                    || !this.backup_view_open()
                    || this.overlays.dialog.is_some()
                {
                    return;
                }
                if shortcuts
                    .as_ref()
                    .is_some_and(|snapshot| snapshot != this.keymap())
                    || !still_selected(
                        this.overlays.backup_selection,
                        request.selected,
                        present,
                        WindowManager::profile_imports(cx)
                            .remaining(&request, this.app.workbench()),
                    )
                {
                    this.show_stale_confirmation(cx);
                    return;
                }
                this.restore_selected_backup(&bytes, &request, present, window, cx);
            });
        })
        .detach();
    }

    fn show_stale_confirmation(&mut self, cx: &mut Context<Self>) {
        self.show_error_toast(
            self.ui_locale().pick(
                "数据已变化，请重新确认。",
                "The data changed. Review it and try again.",
            ),
            cx,
        );
    }

    fn apply_confirmed(
        &mut self,
        action: &DestructiveAction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !action.current(self) {
            self.show_stale_confirmation(cx);
            return;
        }
        match action {
            DestructiveAction::ClearRecent { .. } => {
                if self.catalog().store().is_recent_write_blocked() {
                    self.show_error_toast(
                        s::recent_history_clear_error(
                            self.ui_locale(),
                            std::io::ErrorKind::InvalidData,
                        ),
                        cx,
                    );
                    return;
                }
                self.clear_recent_and_os_history(cx);
            }
            DestructiveAction::ClearDiagnostics(target) => {
                self.plugins()
                    .window()
                    .clear_plugin_diagnostics(&target.plugin_id);
                self.notify_ui(cx);
            }
            DestructiveAction::ClearProgress(_) => self.clear_confirmed_progress(cx),
            DestructiveAction::PruneMissing(_) => self.prune_confirmed_missing(cx),
            DestructiveAction::DeletePreset(preset) => {
                self.delete_custom_preset(&preset.id, Some(w), cx)
            }
            DestructiveAction::ResetShortcuts(_) => self.reset_confirmed_shortcuts(w, cx),
            DestructiveAction::RestoreBackup { confirmed, .. } => {
                if let Some(tx) = confirmed.take() {
                    let _ = tx.send(());
                }
            }
        }
    }

    fn apply_uninstall(
        &mut self,
        target: &UninstallTarget,
        keep_data: bool,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        if !target.current(self) {
            self.show_error_toast(
                iris_app::error_code_label(loc, iris_api::v2::ErrorCode::StaleHandle).to_owned(),
                cx,
            );
            return;
        }
        match target {
            UninstallTarget::Installed { installation, .. } => {
                self.uninstall_plugin(&installation.plugin_id, keep_data, cx)
            }
            UninstallTarget::SafeMode(record) => {
                let Some(id) = record.installation_id.as_deref() else {
                    return;
                };
                // Safe Mode accepts delete_data. The normal host accepts keep_data.
                match self
                    .app
                    .safe_mode_uninstall_plugin(&record.plugin_id, id, !keep_data)
                {
                    Ok(()) => {
                        let toast = if keep_data {
                            ws::safe_mode_uninstalled_toast(loc, target.name())
                        } else {
                            ws::safe_mode_deleted_toast(loc, target.name())
                        };
                        self.show_toast(toast, cx);
                    }
                    Err(err) => self.show_error_toast(err, cx),
                }
                self.notify_ui(cx);
            }
        }
    }
}

impl DialogCx<'_> {
    pub(super) fn destructive(
        &self,
        request: &Confirmation<DestructiveAction>,
    ) -> (SharedString, &'static str, AnyElement) {
        let (title, text, submit) = request.0.labels(self.loc);
        (
            title,
            submit,
            text_label(text, self.t.text_md, self.t.text_dim)
                .w_full()
                .into_any_element(),
        )
    }

    pub(super) fn uninstall(
        &self,
        target: Confirmation<UninstallTarget>,
        keep_data: bool,
    ) -> (SharedString, &'static str, AnyElement) {
        let (loc, t) = (self.loc, self.t);
        let m = self.model.read(self.cx);
        let name = target.0.name();
        let title = match loc {
            UiLocale::ZhHans => format!("卸载「{name}」"),
            UiLocale::En => format!("Uninstall “{name}”"),
        };
        let warnings = match &*target.0 {
            UninstallTarget::Installed { installation, .. } => installation
                .current(m.plugins().list())
                .map(|info| dependency_warnings(m, info, t))
                .unwrap_or_default(),
            UninstallTarget::SafeMode(_) => Vec::new(),
        };
        let keep = toggle(
            "uninstall-keep-data",
            keep_data,
            t,
            None,
            model_listener(self.model, move |this, &next, w, cx| {
                if this.overlays.dialog_in_settings != this.is_settings_window(w) {
                    return;
                }
                if let Some(BuiltinDialog::ConfirmUninstallPlugin {
                    target: current,
                    keep_data: value,
                }) = &mut this.overlays.dialog
                    && *current == target
                    && *value == keep_data
                {
                    *value = next;
                    this.notify_ui(cx);
                }
            }),
        );
        let hint = if keep_data {
            loc.pick(
                "以后重装可以接着用",
                "Use them again if you reinstall the plugin.",
            )
        } else {
            ""
        };
        let deletion_warning = loc.pick(
            "登录信息、插件设置和你给过的授权会一起删掉，不能恢复。",
            "Login details, plugin settings and permissions will be permanently deleted.",
        );
        let content = vstack(12.)
            .w_full()
            .children(warnings)
            .when(!keep_data, |d| {
                d.child(text_label(deletion_warning, t.text_md, t.text_dim))
            })
            .child(
                setting_row(
                    loc.pick("保留登录信息和设置", "Keep login details and settings"),
                    hint,
                    keep,
                    t,
                )
                .border_t_1()
                .pt(px(10.)),
            )
            .into_any_element();
        let submit = super::uninstall_action(loc, keep_data).0;
        (title.into(), submit, content)
    }
}

#[cfg(test)]
mod tests;
