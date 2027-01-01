//! Subpages for General (`Account`, `Files`, `Backup`, `History`) and
//! Appearance (`Presets`), plus the shared `.back` breadcrumb header bar.

use super::{
    ConfirmSpec, SettingsWindow, cmd_button, confirm_buttons, muted_note, on_activate, status_box,
    styled_button, tr,
    types::{Category, SettingsCommand, Subpage},
};
use crate::ui::kit::{
    self, ButtonVariant, ThemeTokens,
    form::{checkbox, toggle},
    icons,
};
use gpui::{AnyElement, Context, Role, SharedString, div, prelude::*, px};

const CHEVRON_LEFT_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M10 3.5 5.5 8l4.5 4.5"/></svg>"#;

pub(super) fn render_back_header(
    subpage: &Subpage,
    parent: Category,
    title: String,
    t: ThemeTokens,
    english: bool,
    cx: &Context<SettingsWindow>,
) -> AnyElement {
    let parent_label = parent.label(english);
    let entity = cx.entity().downgrade();

    let mut trailing: Vec<AnyElement> = Vec::new();
    match subpage {
        Subpage::Presets => {
            for (id, label, variant, cmd) in [
                (
                    "settings-presets-import",
                    tr(english, "导入", "Import"),
                    ButtonVariant::Secondary,
                    SettingsCommand::PresetImport,
                ),
                (
                    "settings-presets-export",
                    tr(english, "导出", "Export"),
                    ButtonVariant::Secondary,
                    SettingsCommand::PresetExport,
                ),
                (
                    "settings-presets-save",
                    tr(english, "保存当前布局", "Save current"),
                    ButtonVariant::Primary,
                    SettingsCommand::PresetSaveCurrent,
                ),
            ] {
                trailing.push(cmd_button(id, label, variant, false, cmd, t, cx).into_any_element());
            }
        }
        Subpage::PluginAdd => {
            trailing.push(
                cmd_button(
                    "settings-plugin-install-file",
                    tr(english, "从文件安装", "Install from file"),
                    ButtonVariant::Secondary,
                    false,
                    SettingsCommand::PluginInstallOffline,
                    t,
                    cx,
                )
                .into_any_element(),
            );
        }
        _ => {}
    }

    div()
        .w_full()
        .flex_none()
        .min_h(px(32.))
        .mb(px(16.))
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .child(
            on_activate(
                div()
                    .id("settings-subpage-back")
                    .accessibility_id("settings-subpage-back")
                    .role(Role::Button)
                    .aria_label(if english {
                        format!("Back to {parent_label}")
                    } else {
                        format!("返回{parent_label}")
                    })
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .py(px(4.))
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .hover(move |s| s.text_color(t.text))
                    .focus_visible(move |s| s.border_color(t.accent)),
                move |_, cx| {
                    let _ = entity.update(cx, |this, cx| {
                        this.open_subpage(parent, None, cx);
                    });
                },
            )
            .child(icons::render_bytes(CHEVRON_LEFT_SVG, px(12.), t.text_dim))
            .child(parent_label),
        )
        .child(
            div()
                .text_size(t.text_sm)
                .text_color(t.text_faint)
                .child("/"),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(80.))
                .text_size(super::page_title_size(t))
                .text_color(t.text)
                .child(title),
        )
        .children(trailing)
        .into_any_element()
}

pub(super) fn render_account(
    view: &SettingsWindow,
    t: ThemeTokens,
    english: bool,
    cx: &Context<SettingsWindow>,
) -> Vec<AnyElement> {
    let g = &view.state.general;
    let mut items = Vec::new();

    items.push(status_box(
        "settings-account-offline",
        tr(
            english,
            "当前版本完全离线运行，不提供在线账号登录、云同步或遥测上传。",
            "This build runs completely offline. Online accounts, cloud sync, and telemetry uploads are unavailable.",
        )
        .into(),
        16.,
        12.,
        8.,
        t,
    ));

    items.push(view.render_section_heading(tr(english, "本机诊断", "Local diagnostics"), false, t));

    if let Some(recording) = g.local_recording {
        let entity = cx.entity().downgrade();
        items.push(
            view.render_action_row(
                "settings-account-local-rec",
                tr(
                    english,
                    "在此窗口记录本机诊断",
                    "Record local diagnostics in this window",
                ),
                Some(tr(
                    english,
                    "仅保留在本机内存中，不会上传",
                    "Stays in memory only; never uploaded",
                )),
                toggle(
                    "settings-account-local-rec-toggle",
                    tr(english, "记录本机诊断", "Record local diagnostics"),
                    recording,
                    None,
                    None,
                    t,
                    move |next, window, cx| {
                        let _ = entity.update(cx, |this, cx| {
                            this.emit(SettingsCommand::SetLocalRecording(*next), window, cx);
                        });
                    },
                )
                .into_any_element(),
                t,
            ),
        );
    }

    let count_desc = if english {
        format!("{} error events recorded locally", g.error_count)
    } else {
        format!("本机已记录 {} 条错误事件", g.error_count)
    };
    items.push(
        view.render_action_row(
            "settings-account-errors",
            tr(english, "本机错误摘要", "Local error summary"),
            Some(count_desc.as_str()),
            cmd_button(
                "settings-account-errors-clear",
                tr(english, "清除", "Clear"),
                ButtonVariant::Secondary,
                g.error_count == 0,
                SettingsCommand::ClearErrorCounts,
                t,
                cx,
            )
            .into_any_element(),
            t,
        ),
    );

    items
}

pub(super) fn render_files(
    view: &SettingsWindow,
    t: ThemeTokens,
    english: bool,
    cx: &Context<SettingsWindow>,
) -> Vec<AnyElement> {
    let g = &view.state.general;
    let note = if g.associations_note.is_empty() {
        tr(
            english,
            "请在系统文件管理器中将默认打开方式设为 Iris。",
            "Set Iris as default player through your system file manager.",
        )
    } else {
        g.associations_note.as_str()
    };

    vec![
        view.render_action_row(
            "settings-files-assoc",
            tr(
                english,
                "用 Iris 打开视频和图片",
                "Open video and image files with Iris",
            ),
            Some(note),
            cmd_button(
                "settings-files-assoc-btn",
                if g.associations_supported {
                    tr(english, "打开设置", "Open settings")
                } else {
                    tr(english, "查看步骤", "View steps")
                },
                ButtonVariant::Secondary,
                false,
                SettingsCommand::OpenFileAssociationsHelp,
                t,
                cx,
            )
            .into_any_element(),
            t,
        ),
    ]
}

pub(super) fn render_backup(
    view: &SettingsWindow,
    t: ThemeTokens,
    english: bool,
    cx: &Context<SettingsWindow>,
) -> Vec<AnyElement> {
    let g = &view.state.general;
    let mut items = Vec::new();

    if let Some(status) = &g.backup_status {
        items.push(status_box(
            "settings-backup-status",
            status.clone(),
            16.,
            12.,
            8.,
            t,
        ));
    }

    items.push(view.render_section_heading(
        tr(english, "备份与还原内容", "Include in backup"),
        false,
        t,
    ));

    let sec = view.backup_sections;
    let bookmarks_desc = if english {
        format!("{} saved favorites in this profile", g.bookmarks_count)
    } else {
        format!("当前资料中的收藏与书签（{} 条）", g.bookmarks_count)
    };
    let sections: [(&str, &str, String, bool, u8); 4] = [
        (
            "settings-backup-sec-settings",
            tr(english, "设置", "Settings"),
            tr(
                english,
                "外观、播放、字幕音频与窗口偏好",
                "Appearance, playback, tracks, and window preferences",
            )
            .to_owned(),
            sec.settings,
            0,
        ),
        (
            "settings-backup-sec-shortcuts",
            tr(english, "快捷键", "Shortcuts"),
            if g.shortcuts_persisted {
                tr(
                    english,
                    "已保存的按键方案与自定义快捷键",
                    "Saved keymap scheme and custom bindings",
                )
            } else {
                tr(
                    english,
                    "当前尚未保存自定义快捷键文件",
                    "No saved keymap file yet",
                )
            }
            .to_owned(),
            sec.shortcuts,
            1,
        ),
        (
            "settings-backup-sec-presets",
            tr(english, "工作区预设", "Workspace presets"),
            if g.presets_persisted {
                tr(english, "已保存的个人工作区布局", "Saved workspace layouts")
            } else {
                tr(
                    english,
                    "当前尚未保存个人工作区预设",
                    "No saved presets file yet",
                )
            }
            .to_owned(),
            sec.presets,
            2,
        ),
        (
            "settings-backup-sec-bookmarks",
            tr(english, "书签", "Bookmarks"),
            bookmarks_desc,
            sec.bookmarks,
            3,
        ),
    ];

    for (id, label, desc, checked, slot) in sections {
        let e_cb = cx.entity().downgrade();
        let cb_row = div()
            .w_full()
            .flex_none()
            // The box lines up with the page text, past its own focus frame.
            .ml(px(-5.))
            .min_h(px(40.))
            .py(px(8.))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(2.))
            .child(checkbox(
                id,
                checked,
                label,
                None,
                None,
                t,
                move |next, _, cx| {
                    let _ = e_cb.update(cx, |this, cx| {
                        match slot {
                            0 => this.backup_sections.settings = *next,
                            1 => this.backup_sections.shortcuts = *next,
                            2 => this.backup_sections.presets = *next,
                            _ => this.backup_sections.bookmarks = *next,
                        }
                        cx.notify();
                    });
                },
            ))
            .child(
                div()
                    .pl(px(5.) + t.icon_sm + px(4.) + t.sp_2)
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(desc),
            )
            .into_any_element();
        items.push(cb_row);
    }

    let can_act = view.state.persisted && sec.any();
    let backup_btn = |id: &'static str, label, variant, export: bool| {
        let e = cx.entity().downgrade();
        styled_button(id, label, variant, t)
            .h(t.control_h_md)
            .disabled(!can_act)
            .on_press(move |window, cx| {
                let _ = e.update(cx, |this, cx| {
                    let cmd = if export {
                        SettingsCommand::BackupExport(this.backup_sections)
                    } else {
                        SettingsCommand::BackupRestore(this.backup_sections)
                    };
                    this.emit(cmd, window, cx);
                });
            })
    };
    items.push(
        div()
            .w_full()
            .flex_none()
            .pt(px(14.))
            .flex()
            .justify_end()
            .gap(px(8.))
            .child(backup_btn(
                "settings-backup-restore-btn",
                tr(english, "从文件还原", "Restore from file"),
                ButtonVariant::Secondary,
                false,
            ))
            .child(backup_btn(
                "settings-backup-export-btn",
                tr(english, "导出备份", "Export backup"),
                ButtonVariant::Primary,
                true,
            ))
            .into_any_element(),
    );

    items.push(muted_note(
        tr(
            english,
            "备份不包含登录信息、系统凭据与插件密钥。",
            "Backups never include login credentials, vault keys, or plugin secrets.",
        ),
        12.,
        t,
    ));

    items
}

pub(super) fn render_history(
    view: &SettingsWindow,
    t: ThemeTokens,
    english: bool,
    cx: &Context<SettingsWindow>,
) -> Vec<AnyElement> {
    let g = &view.state.general;
    let mut items = Vec::new();

    if let Some(status) = &g.history_status {
        items.push(status_box(
            "settings-history-status",
            status.clone(),
            16.,
            12.,
            8.,
            t,
        ));
    }

    let recent_desc = if english {
        format!(
            "{} recent records shown when nothing is open",
            g.recent_count
        )
    } else {
        format!(
            "没有打开文件时显示的最近打开记录（当前 {} 条）",
            g.recent_count
        )
    };
    let progress_desc = if english {
        format!("{} saved playback positions", g.progress_count)
    } else {
        format!("每个文件上次看到的位置（当前 {} 条）", g.progress_count)
    };
    for (key, title, desc, ask, confirm, disabled, cmd) in [
        (
            "prune-missing",
            tr(english, "清理失效记录", "Missing local files"),
            tr(
                english,
                "移除磁盘上已不存在的本地最近打开与播放进度记录",
                "Remove recent and progress entries whose local files no longer exist",
            ),
            tr(english, "清理", "Prune"),
            tr(english, "确认清理", "Confirm prune"),
            !view.state.persisted,
            SettingsCommand::PruneMissing,
        ),
        (
            "clear-recent",
            tr(english, "最近打开", "Recent files"),
            recent_desc.as_str(),
            tr(english, "全部清除", "Clear all"),
            tr(english, "确认清除", "Confirm clear"),
            !view.state.persisted || g.recent_count == 0,
            SettingsCommand::ClearRecent,
        ),
        (
            "clear-progress",
            tr(english, "播放进度", "Playback progress"),
            progress_desc.as_str(),
            tr(english, "全部清除", "Clear all"),
            tr(english, "确认清除", "Confirm clear"),
            !view.state.persisted || g.progress_count == 0,
            SettingsCommand::ClearProgress,
        ),
    ] {
        let trailing = confirm_buttons(
            view,
            ConfirmSpec {
                key: key.to_owned(),
                ask_id: SharedString::from(format!("settings-{key}")),
                cancel_id: SharedString::from(format!("settings-{key}-cancel")),
                confirm_id: SharedString::from(format!("settings-{key}-confirm")),
                ask_label: ask,
                confirm_label: confirm,
                ask_variant: ButtonVariant::Danger,
                disabled,
                gap: 6.,
                command: cmd,
            },
            t,
            english,
            cx,
        );
        items.push(view.render_action_row(
            &format!("settings-{key}-row"),
            title,
            Some(desc),
            trailing,
            t,
        ));
    }

    items.push(
        view.render_action_row(
            "settings-history-dir",
            tr(english, "数据文件夹", "Data folder"),
            g.profile_dir_label.as_deref(),
            cmd_button(
                "settings-history-dir-btn",
                tr(english, "显示位置", "Reveal"),
                ButtonVariant::Secondary,
                g.profile_dir_label.is_none(),
                SettingsCommand::RevealProfileDir,
                t,
                cx,
            )
            .into_any_element(),
            t,
        ),
    );

    items
}

pub(super) fn render_presets(
    view: &SettingsWindow,
    t: ThemeTokens,
    english: bool,
    cx: &Context<SettingsWindow>,
) -> Vec<AnyElement> {
    let presets = &view.state.presets;
    if presets.items.is_empty() {
        return vec![muted_note(
            tr(
                english,
                "当前窗口暂无可用的工作区预设。",
                "No workspace presets available in this window.",
            ),
            18.,
            t,
        )];
    }

    let mut items = Vec::new();
    for (idx, preset) in presets.items.iter().enumerate() {
        let pid_sel = preset.id.clone();
        let pid_del = preset.id.clone();
        let active = preset.active;
        let entity_sel = cx.entity().downgrade();
        let row_id = SharedString::from(format!("settings-preset-{idx}"));

        let delete_btn = preset.deletable.then(|| {
            confirm_buttons(
                view,
                ConfirmSpec {
                    key: format!("preset-del:{}", preset.id),
                    ask_id: SharedString::from(format!("settings-preset-del-{idx}")),
                    cancel_id: SharedString::from(format!("settings-preset-del-no-{idx}")),
                    confirm_id: SharedString::from(format!("settings-preset-del-yes-{idx}")),
                    ask_label: tr(english, "删除", "Delete"),
                    confirm_label: tr(english, "确认删除", "Delete"),
                    ask_variant: ButtonVariant::Ghost,
                    disabled: false,
                    gap: 6.,
                    command: SettingsCommand::PresetDelete(pid_del.clone()),
                },
                t,
                english,
                cx,
            )
        });

        items.push(
            div()
                .w_full()
                .flex_none()
                .min_h(px(40.))
                .py(px(8.))
                .flex()
                .items_center()
                .gap(px(12.))
                .child(
                    on_activate(
                        div()
                            .id(row_id.clone())
                            .accessibility_id(row_id)
                            .role(Role::Button)
                            .aria_label(preset.label.clone())
                            .aria_selected(active)
                            .cursor_pointer()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(px(2.)),
                        move |window, cx| {
                            let _ = entity_sel.update(cx, |this, cx| {
                                this.emit(
                                    SettingsCommand::PresetSelect(pid_sel.clone()),
                                    window,
                                    cx,
                                );
                            });
                        },
                    )
                    .child(
                        div()
                            .text_size(t.text_md)
                            .text_color(t.text)
                            .child(preset.label.clone()),
                    )
                    .when(!preset.desc.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(t.text_sm)
                                .text_color(t.text_dim)
                                .child(preset.desc.clone()),
                        )
                    }),
                )
                .children(delete_btn)
                .when(active, |d| {
                    d.child(icons::render(
                        kit::Glyph::Check,
                        kit::IconSize::Md,
                        t.accent,
                        t,
                    ))
                })
                .into_any_element(),
        );
    }

    items.push(muted_note(
        tr(
            english,
            "单击一行即可切换到对应工作区预设。",
            "Click a row to apply a workspace preset to the main window.",
        ),
        12.,
        t,
    ));
    items
}
