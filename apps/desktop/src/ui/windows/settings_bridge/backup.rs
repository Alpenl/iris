//! File selection is scoped to the originating settings window. Only the
//! confirmed intersection may enter the profile worker's normal write queue.
use super::{Desktop, Windows, english_pref, prompt_single_path, settings_target, shortcuts, tr};
use crate::{profile::ProfileClient, startup::Mode};
use gpui::{App, AsyncApp, PromptButton, PromptLevel, WeakEntity, WindowHandle, WindowId};
use iris_data::{
    backup::{
        BackupSections, SelectionChecks, SelectiveBackupReport, SelectiveRestore, export_selective,
    },
    db::DbError,
};
use std::path::{Path, PathBuf};

const CHECKS: SelectionChecks = SelectionChecks {
    shortcuts: shortcuts::validate_keyboard,
    preset: Desktop::validate_personal_preset,
};

struct Request {
    settings: WindowId,
    owner: WeakEntity<Desktop>,
    client: ProfileClient,
    sections: BackupSections,
    english: bool,
}

fn summary(report: SelectiveBackupReport, english: bool) -> String {
    let mut parts = Vec::new();
    if report.settings {
        parts.push(tr(english, "设置", "Settings").to_owned());
    }
    if report.shortcuts {
        parts.push(tr(english, "快捷键", "Shortcuts").to_owned());
    }
    if report.presets != 0 {
        parts.push(tr(english, "本窗口个人预设", "This window’s personal preset").to_owned());
    }
    if report.bookmarks > 0 || parts.is_empty() {
        parts.push(if english {
            format!("{} favorites", report.bookmarks)
        } else {
            format!("{} 条收藏", report.bookmarks)
        });
    }
    parts.join(tr(english, "、", ", "))
}

fn restore_details(report: SelectiveBackupReport, english: bool) -> String {
    let mut text = summary(report, english);
    if report.settings || report.shortcuts || report.presets > 0 {
        text.push_str(tr(english,
            "\n上述设置、快捷键或个人预设会替换当前值。其他项目保持不变。",
            "\nListed settings, shortcuts, or personal preset will replace their current values. Other sections stay unchanged."));
    }
    if report.presets > 0 {
        text.push_str(tr(
            english,
            "\n个人预设仅保留在本窗口，请到工作区预设中应用。",
            "\nThe personal preset stays in this window. Apply it from Workspace Presets.",
        ));
    }
    if report.bookmarks > 0 {
        text.push_str(tr(
            english,
            "\n只添加缺少的收藏。",
            "\nOnly missing favorites will be added.",
        ));
    }
    text
}

impl Request {
    fn current_profile(&self, cx: &App) -> bool {
        let w = cx.global::<Windows>();
        !w.quitting
            && w.profile.as_ref().is_some_and(|current| {
                current.session_id() == self.client.session_id()
                    && current.profile_id() == self.client.profile_id()
            })
    }

    fn target(&self, cx: &App) -> Result<WindowHandle<Desktop>, DbError> {
        let target =
            settings_target(self.settings, Mode::Normal, &self.owner, cx).ok_or(DbError::Stale)?;
        let host = cx
            .global::<Windows>()
            .settings
            .as_ref()
            .ok_or(DbError::Stale)?;
        if !self.current_profile(cx)
            || host
                .handle
                .read(cx)
                .map_err(|_| DbError::Stale)?
                .backup_selection()
                != Some(self.sections)
        {
            return Err(DbError::Stale);
        }
        Ok(target)
    }

    fn preset(&self, cx: &App) -> Result<Option<String>, DbError> {
        let target = self.target(cx)?;
        if !self.sections.presets {
            return Ok(None);
        }
        target
            .read(cx)
            .map_err(|_| DbError::Stale)?
            .personal_preset()
            .map_err(|_| DbError::Stale)
    }

    fn check_preset(
        &self,
        expected: Option<&str>,
        restore_preset: bool,
        cx: &App,
    ) -> Result<(), DbError> {
        let target = self.target(cx)?;
        if restore_preset
            && !target
                .read(cx)
                .map_err(|_| DbError::Stale)?
                .accepts_personal_preset(expected)
        {
            return Err(DbError::Conflict);
        }
        Ok(())
    }

    async fn export(
        &self,
        path: PathBuf,
        cx: &mut AsyncApp,
    ) -> Result<SelectiveBackupReport, DbError> {
        let preset = cx.update(|cx| self.preset(cx))?;
        let sections = self.sections;
        self.client
            .submit(move |db| export_selective(db, &path, sections, preset, CHECKS))
            .map_err(|_| DbError::Busy)?
            .recv()
            .await
            .map_err(|_| DbError::Stale)?
    }

    async fn restore(
        &self,
        path: PathBuf,
        cx: &mut AsyncApp,
    ) -> Result<Option<SelectiveBackupReport>, DbError> {
        let expected = cx.update(|cx| self.preset(cx))?;
        let sections = self.sections;
        let review = self
            .client
            .submit(move |db| SelectiveRestore::review(db, &path, sections, CHECKS))
            .map_err(|_| DbError::Busy)?
            .recv()
            .await
            .map_err(|_| DbError::Stale)??;
        let report = review.report();
        let preset = review.preset().map(str::to_owned);
        let en = self.english;
        let prompt = cx.update(|cx| {
            self.check_preset(expected.as_deref(), preset.is_some(), cx)?;
            let handle = cx
                .global::<Windows>()
                .settings
                .as_ref()
                .ok_or(DbError::Stale)?
                .handle;
            handle
                .update(cx, |_, window, cx| {
                    window.prompt(
                        PromptLevel::Warning,
                        tr(en, "还原以下备份内容？", "Restore these backup items?"),
                        Some(&restore_details(report, en)),
                        &[
                            PromptButton::cancel(tr(en, "取消", "Cancel")),
                            PromptButton::new(tr(en, "确认还原", "Restore")),
                        ],
                        cx,
                    )
                })
                .map_err(|_| DbError::Stale)
        })?;
        if !matches!(prompt.await, Ok(1)) {
            return Ok(None);
        }
        cx.update(|cx| self.check_preset(expected.as_deref(), preset.is_some(), cx))?;
        let client = &self.client;
        if report.settings {
            let (order, pending) = cx
                .update(|cx| {
                    cx.global_mut::<Windows>()
                        .submit_review(Mode::Normal, client, |base| {
                            client.restore_preferences(base, review)
                        })
                })
                .map_err(|_| DbError::Busy)?;
            let result = pending.recv().await.unwrap_or(Err(DbError::Stale));
            let error = result.as_ref().err().copied();
            let live =
                cx.update(|cx| Windows::finish_review(order, client.clone(), result.ok(), cx));
            if !live {
                return Err(DbError::Stale);
            }
            if let Some(error) = error {
                return Err(error);
            }
        } else {
            client
                .submit(move |db| review.confirm(db, None))
                .map_err(|_| DbError::Busy)?
                .recv()
                .await
                .map_err(|_| DbError::Stale)??;
        }
        if let Some(preset) = preset {
            cx.update(|cx| {
                let target = self.target(cx)?;
                target
                    .update(cx, |view, _, cx| {
                        view.restore_personal_preset(expected.as_deref(), &preset, cx)
                    })
                    .is_ok_and(|applied| applied)
                    .then_some(())
                    .ok_or(DbError::Stale)
            })?;
        }
        Ok(Some(report))
    }

    fn finish(
        &self,
        export: bool,
        result: Result<Option<SelectiveBackupReport>, DbError>,
        cx: &mut App,
    ) {
        if !self.current_profile(cx) || matches!(result, Ok(None)) {
            return;
        }
        // The profile may have completed a write after the settings surface
        // closed. Refresh actual persisted sections even on interrupted work.
        if !export {
            cx.global_mut::<Windows>().bridge.counts_loaded = false;
            Windows::refresh_settings_metadata(Mode::Normal, cx);
        }
        if self.target(cx).is_err() {
            return;
        }
        let en = self.english;
        let status = match result {
            Ok(Some(report)) => {
                let verb = if export {tr(en,"已导出备份","Exported")} else {tr(en,"已还原","Restored")};
                format!("{verb} · {}",summary(report,en))
            }
            Ok(None) => return,
            Err(DbError::Busy) => tr(en,"正在保存其他更改，请稍后重试。","Other changes are being saved. Try again shortly.").to_owned(),
            Err(_) if export => tr(en,
                "无法导出，请选用新文件名并检查所选项目能否读取。",
                "Could not export. Choose a new file name and check the selected items.").to_owned(),
            Err(_) => tr(en,
                "未能完成还原。请检查备份文件、所选项目与当前更改，关闭预设编辑后重新预览。",
                "Restore did not complete. Check the file, selected sections, and current changes. Finish editing presets before trying again.").to_owned(),
        };
        cx.global_mut::<Windows>().bridge.backup_status = Some(status.into());
        Windows::sync_settings_for(Mode::Normal, Some(self.owner.clone()), None, cx);
    }
}

impl Windows {
    pub(super) fn run_backup_flow(
        settings: WindowId,
        mode: Mode,
        owner: WeakEntity<Desktop>,
        export: bool,
        sections: BackupSections,
        cx: &mut App,
    ) {
        if mode != Mode::Normal || !sections.any() {
            return;
        }
        let Some(client) = cx.global::<Self>().profile.clone() else {
            return;
        };
        let english = english_pref(cx);
        let request = Request {
            settings,
            owner,
            client,
            sections,
            english,
        };
        if export {
            let picker = cx.prompt_for_new_path(Path::new(""), Some("iris-profile-backup.json"));
            cx.spawn(async move |cx| {
                let Ok(Ok(Some(path))) = picker.await else {
                    return;
                };
                let result = request.export(path, cx).await.map(Some);
                cx.update(|cx| request.finish(true, result, cx));
            })
            .detach();
        } else {
            let picker = prompt_single_path(
                cx,
                true,
                false,
                tr(
                    english,
                    "选择要还原的备份文件",
                    "Choose a backup file to restore",
                ),
            );
            cx.spawn(async move |cx| {
                let Some(path) = picker.await else {
                    return;
                };
                let result = request.restore(path, cx).await;
                cx.update(|cx| request.finish(false, result, cx));
            })
            .detach();
        }
    }
}
