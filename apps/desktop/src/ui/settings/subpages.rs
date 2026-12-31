//! Subpages for General (`Account`, `Files`, `Backup`, `History`) and
//! Appearance (`Presets`), plus the shared `.back` breadcrumb header bar.

use super::{
    SettingsWindow,
    types::{Category, SettingsCommand, Subpage},
};
use crate::ui::kit::{
    self, BannerTone, ThemeTokens,
    form::{checkbox, toggle},
    icons,
};
use gpui::{
    AccessibleAction, AnyElement, Context, FontWeight, Role, SharedString, div, prelude::*, px,
};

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
    let entity_ax = entity.clone();

    let mut trailing: Vec<AnyElement> = Vec::new();
    match subpage {
        Subpage::Presets => {
            let e_imp = cx.entity().downgrade();
            let e_exp = e_imp.clone();
            let e_save = e_imp.clone();
            trailing.push(
                kit::Button::secondary(
                    "settings-presets-import",
                    if english { "Import" } else { "导入" },
                    t,
                )
                .h(t.control_h_md)
                .on_press(move |window, cx| {
                    let _ = e_imp.update(cx, |this, cx| {
                        this.emit(SettingsCommand::PresetImport, window, cx);
                    });
                })
                .into_any_element(),
            );
            trailing.push(
                kit::Button::secondary(
                    "settings-presets-export",
                    if english { "Export" } else { "导出" },
                    t,
                )
                .h(t.control_h_md)
                .on_press(move |window, cx| {
                    let _ = e_exp.update(cx, |this, cx| {
                        this.emit(SettingsCommand::PresetExport, window, cx);
                    });
                })
                .into_any_element(),
            );
            trailing.push(
                kit::Button::primary(
                    "settings-presets-save",
                    if english {
                        "Save current"
                    } else {
                        "保存当前布局"
                    },
                    t,
                )
                .h(t.control_h_md)
                .on_press(move |window, cx| {
                    let _ = e_save.update(cx, |this, cx| {
                        this.emit(SettingsCommand::PresetSaveCurrent, window, cx);
                    });
                })
                .into_any_element(),
            );
        }
        Subpage::PluginAdd => {
            let e_file = cx.entity().downgrade();
            trailing.push(
                kit::Button::secondary(
                    "settings-plugin-install-file",
                    if english {
                        "Install from file"
                    } else {
                        "从文件安装"
                    },
                    t,
                )
                .h(t.control_h_md)
                .on_press(move |window, cx| {
                    let _ = e_file.update(cx, |this, cx| {
                        this.emit(SettingsCommand::PluginInstallOffline, window, cx);
                    });
                })
                .into_any_element(),
            );
        }
        _ => {}
    }

    div()
        .w_full()
        .flex_none()
        .min_h(px(34.))
        .mb(px(10.))
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .child(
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
                .focus_visible(move |s| s.border_color(t.accent))
                .on_click(move |_, _, cx| {
                    let _ = entity.update(cx, |this, cx| {
                        this.open_subpage(parent, None, cx);
                    });
                })
                .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
                    let _ = entity_ax.update(cx, |this, cx| {
                        this.open_subpage(parent, None, cx);
                    });
                })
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
                .text_size(t.text_md)
                .font_weight(FontWeight::MEDIUM)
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

    items.push(
        div()
            .w_full()
            .flex_none()
            .mb(px(12.))
            .px(px(10.))
            .py(px(7.))
            .bg(t.bg)
            .border_1()
            .border_color(t.line)
            .child(kit::status_banner(
                "settings-account-offline",
                if english {
                    "This build runs completely offline. Online accounts, cloud sync, and telemetry uploads are unavailable."
                } else {
                    "当前版本完全离线运行，不提供在线账号登录、云同步或遥测上传。"
                },
                BannerTone::Info,
                t,
            ))
            .into_any_element(),
    );

    items.push(view.render_section_heading(
        if english {
            "Local diagnostics"
        } else {
            "本机诊断"
        },
        false,
        t,
    ));

    if let Some(recording) = g.local_recording {
        let entity = cx.entity().downgrade();
        items.push(
            view.render_action_row(
                "settings-account-local-rec",
                if english {
                    "Record local diagnostics in this window"
                } else {
                    "在此窗口记录本机诊断"
                },
                Some(if english {
                    "Stays in memory only; never uploaded"
                } else {
                    "仅保留在本机内存中，不会上传"
                }),
                toggle(
                    "settings-account-local-rec-toggle",
                    if english {
                        "Record local diagnostics"
                    } else {
                        "记录本机诊断"
                    },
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
    let entity_clr = cx.entity().downgrade();
    items.push(
        view.render_action_row(
            "settings-account-errors",
            if english {
                "Local error summary"
            } else {
                "本机错误摘要"
            },
            Some(count_desc.as_str()),
            kit::Button::secondary(
                "settings-account-errors-clear",
                if english { "Clear" } else { "清除" },
                t,
            )
            .h(t.control_h_md)
            .disabled(g.error_count == 0)
            .on_press(move |window, cx| {
                let _ = entity_clr.update(cx, |this, cx| {
                    this.emit(SettingsCommand::ClearErrorCounts, window, cx);
                });
            })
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
    let entity = cx.entity().downgrade();
    let note = if g.associations_note.is_empty() {
        if english {
            "Set Iris as default player through your system file manager."
        } else {
            "请在系统文件管理器中将默认打开方式设为 Iris。"
        }
    } else {
        g.associations_note.as_str()
    };

    vec![
        view.render_action_row(
            "settings-files-assoc",
            if english {
                "Open video and image files with Iris"
            } else {
                "用 Iris 打开视频和图片"
            },
            Some(note),
            kit::Button::secondary(
                "settings-files-assoc-btn",
                if g.associations_supported {
                    if english {
                        "Open settings"
                    } else {
                        "打开设置"
                    }
                } else if english {
                    "View steps"
                } else {
                    "查看步骤"
                },
                t,
            )
            .h(t.control_h_md)
            .on_press(move |window, cx| {
                let _ = entity.update(cx, |this, cx| {
                    this.emit(SettingsCommand::OpenFileAssociationsHelp, window, cx);
                });
            })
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
        items.push(
            div()
                .w_full()
                .flex_none()
                .mb(px(12.))
                .px(px(10.))
                .py(px(7.))
                .bg(t.bg)
                .border_1()
                .border_color(t.line)
                .child(kit::status_banner(
                    "settings-backup-status",
                    status.clone(),
                    BannerTone::Info,
                    t,
                ))
                .into_any_element(),
        );
    }

    items.push(view.render_section_heading(
        if english {
            "Include in backup"
        } else {
            "备份与还原内容"
        },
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
            if english { "Settings" } else { "设置" },
            if english {
                "Appearance, playback, tracks, and window preferences"
            } else {
                "外观、播放、字幕音频与窗口偏好"
            }
            .to_owned(),
            sec.settings,
            0,
        ),
        (
            "settings-backup-sec-shortcuts",
            if english { "Shortcuts" } else { "快捷键" },
            if g.shortcuts_persisted {
                if english {
                    "Saved keymap scheme and custom bindings"
                } else {
                    "已保存的按键方案与自定义快捷键"
                }
            } else if english {
                "No saved keymap file yet"
            } else {
                "当前尚未保存自定义快捷键文件"
            }
            .to_owned(),
            sec.shortcuts,
            1,
        ),
        (
            "settings-backup-sec-presets",
            if english {
                "Workspace presets"
            } else {
                "工作区预设"
            },
            if g.presets_persisted {
                if english {
                    "Saved workspace layouts"
                } else {
                    "已保存的个人工作区布局"
                }
            } else if english {
                "No saved presets file yet"
            } else {
                "当前尚未保存个人工作区预设"
            }
            .to_owned(),
            sec.presets,
            2,
        ),
        (
            "settings-backup-sec-bookmarks",
            if english { "Bookmarks" } else { "书签" },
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
            .min_h(px(42.))
            .py(px(6.))
            .border_b_1()
            .border_color(t.line)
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
                    .pl(px(24.))
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(desc),
            )
            .into_any_element();
        items.push(cb_row);
    }

    let can_act = view.state.persisted && sec.any();
    let e_exp = cx.entity().downgrade();
    let e_imp = e_exp.clone();
    items.push(
        div()
            .w_full()
            .flex_none()
            .pt(px(14.))
            .flex()
            .justify_end()
            .gap(px(8.))
            .child(
                kit::Button::secondary(
                    "settings-backup-restore-btn",
                    if english {
                        "Restore from file"
                    } else {
                        "从文件还原"
                    },
                    t,
                )
                .h(t.control_h_md)
                .disabled(!can_act)
                .on_press(move |window, cx| {
                    let _ = e_imp.update(cx, |this, cx| {
                        this.emit(
                            SettingsCommand::BackupRestore(this.backup_sections),
                            window,
                            cx,
                        );
                    });
                }),
            )
            .child(
                kit::Button::primary(
                    "settings-backup-export-btn",
                    if english {
                        "Export backup"
                    } else {
                        "导出备份"
                    },
                    t,
                )
                .h(t.control_h_md)
                .disabled(!can_act)
                .on_press(move |window, cx| {
                    let _ = e_exp.update(cx, |this, cx| {
                        this.emit(
                            SettingsCommand::BackupExport(this.backup_sections),
                            window,
                            cx,
                        );
                    });
                }),
            )
            .into_any_element(),
    );

    items.push(
        div()
            .w_full()
            .pt(px(12.))
            .text_size(t.text_sm)
            .text_color(t.text_dim)
            .child(if english {
                "Backups never include login credentials, vault keys, or plugin secrets."
            } else {
                "备份不包含登录信息、系统凭据与插件密钥。"
            })
            .into_any_element(),
    );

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
        items.push(
            div()
                .w_full()
                .flex_none()
                .mb(px(12.))
                .px(px(10.))
                .py(px(7.))
                .bg(t.bg)
                .border_1()
                .border_color(t.line)
                .child(kit::status_banner(
                    "settings-history-status",
                    status.clone(),
                    BannerTone::Info,
                    t,
                ))
                .into_any_element(),
        );
    }

    items.push(render_confirm_danger_row(
        view,
        "prune-missing",
        if english {
            "Missing local files"
        } else {
            "清理失效记录"
        },
        if english {
            "Remove recent and progress entries whose local files no longer exist"
        } else {
            "移除磁盘上已不存在的本地最近打开与播放进度记录"
        },
        if english { "Prune" } else { "清理" },
        if english {
            "Confirm prune"
        } else {
            "确认清理"
        },
        !view.state.persisted,
        SettingsCommand::PruneMissing,
        t,
        english,
        cx,
    ));

    let recent_desc = if english {
        format!(
            "{} recent records shown on welcome page and sidebar",
            g.recent_count
        )
    } else {
        format!("欢迎页与侧栏中的最近打开记录（当前 {} 条）", g.recent_count)
    };
    items.push(render_confirm_danger_row(
        view,
        "clear-recent",
        if english {
            "Recent files"
        } else {
            "最近打开"
        },
        &recent_desc,
        if english { "Clear all" } else { "全部清除" },
        if english {
            "Confirm clear"
        } else {
            "确认清除"
        },
        !view.state.persisted || g.recent_count == 0,
        SettingsCommand::ClearRecent,
        t,
        english,
        cx,
    ));

    let progress_desc = if english {
        format!("{} saved playback positions", g.progress_count)
    } else {
        format!("每个文件上次看到的位置（当前 {} 条）", g.progress_count)
    };
    items.push(render_confirm_danger_row(
        view,
        "clear-progress",
        if english {
            "Playback progress"
        } else {
            "播放进度"
        },
        &progress_desc,
        if english { "Clear all" } else { "全部清除" },
        if english {
            "Confirm clear"
        } else {
            "确认清除"
        },
        !view.state.persisted || g.progress_count == 0,
        SettingsCommand::ClearProgress,
        t,
        english,
        cx,
    ));

    let e_dir = cx.entity().downgrade();
    items.push(
        view.render_action_row(
            "settings-history-dir",
            if english {
                "Data folder"
            } else {
                "数据文件夹"
            },
            g.profile_dir_label.as_deref(),
            kit::Button::secondary(
                "settings-history-dir-btn",
                if english { "Reveal" } else { "显示位置" },
                t,
            )
            .h(t.control_h_md)
            .disabled(g.profile_dir_label.is_none())
            .on_press(move |window, cx| {
                let _ = e_dir.update(cx, |this, cx| {
                    this.emit(SettingsCommand::RevealProfileDir, window, cx);
                });
            })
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
        return vec![
            div()
                .w_full()
                .py(px(18.))
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(if english {
                    "No workspace presets available in this window."
                } else {
                    "当前窗口暂无可用的工作区预设。"
                })
                .into_any_element(),
        ];
    }

    let mut items = Vec::new();
    for (idx, preset) in presets.items.iter().enumerate() {
        let pid_sel = preset.id.clone();
        let pid_sel_ax = preset.id.clone();
        let pid_del = preset.id.clone();
        let active = preset.active;
        let entity_sel = cx.entity().downgrade();
        let entity_sel_ax = entity_sel.clone();
        let row_id = SharedString::from(format!("settings-preset-{idx}"));

        let delete_btn = preset.deletable.then(|| {
            let key = format!("preset-del:{}", preset.id);
            let confirming = view.confirm_key.as_deref() == Some(key.as_str());
            if confirming {
                let e_yes = cx.entity().downgrade();
                let e_no = e_yes.clone();
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        kit::Button::secondary(
                            SharedString::from(format!("settings-preset-del-no-{idx}")),
                            if english { "Cancel" } else { "取消" },
                            t,
                        )
                        .h(t.control_h_md)
                        .on_press(move |_, cx| {
                            let _ = e_no.update(cx, |this, cx| {
                                this.confirm_key = None;
                                cx.notify();
                            });
                        }),
                    )
                    .child(
                        kit::Button::danger(
                            SharedString::from(format!("settings-preset-del-yes-{idx}")),
                            if english { "Delete" } else { "确认删除" },
                            t,
                        )
                        .h(t.control_h_md)
                        .on_press(move |window, cx| {
                            let _ = e_yes.update(cx, |this, cx| {
                                this.confirm_key = None;
                                this.emit(
                                    SettingsCommand::PresetDelete(pid_del.clone()),
                                    window,
                                    cx,
                                );
                                cx.notify();
                            });
                        }),
                    )
                    .into_any_element()
            } else {
                let e_ask = cx.entity().downgrade();
                kit::Button::ghost(
                    SharedString::from(format!("settings-preset-del-{idx}")),
                    if english { "Delete" } else { "删除" },
                    t,
                )
                .h(t.control_h_md)
                .on_press(move |_, cx| {
                    let _ = e_ask.update(cx, |this, cx| {
                        this.confirm_key = Some(key.clone());
                        cx.notify();
                    });
                })
                .into_any_element()
            }
        });

        items.push(
            div()
                .w_full()
                .flex_none()
                .min_h(px(46.))
                .py(px(7.))
                .border_b_1()
                .border_color(t.line)
                .flex()
                .items_center()
                .gap(px(12.))
                .child(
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
                        .gap(px(2.))
                        .on_click(move |_, window, cx| {
                            let _ = entity_sel.update(cx, |this, cx| {
                                this.emit(
                                    SettingsCommand::PresetSelect(pid_sel.clone()),
                                    window,
                                    cx,
                                );
                            });
                        })
                        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                            let _ = entity_sel_ax.update(cx, |this, cx| {
                                this.emit(
                                    SettingsCommand::PresetSelect(pid_sel_ax.clone()),
                                    window,
                                    cx,
                                );
                            });
                        })
                        .child(
                            div()
                                .text_size(t.text_md)
                                .font_weight(FontWeight::MEDIUM)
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

    items.push(
        div()
            .w_full()
            .pt(px(12.))
            .text_size(t.text_sm)
            .text_color(t.text_dim)
            .child(if english {
                "Click a row to apply a workspace preset to the main window."
            } else {
                "单击一行即可切换到对应工作区预设。"
            })
            .into_any_element(),
    );
    items
}

#[allow(clippy::too_many_arguments)]
fn render_confirm_danger_row(
    view: &SettingsWindow,
    key: &str,
    title: &str,
    desc: &str,
    ask_label: &str,
    confirm_label: &str,
    disabled: bool,
    command: SettingsCommand,
    t: ThemeTokens,
    english: bool,
    cx: &Context<SettingsWindow>,
) -> AnyElement {
    let confirming = !disabled && view.confirm_key.as_deref() == Some(key);
    let trailing = if confirming {
        let e_yes = cx.entity().downgrade();
        let e_no = e_yes.clone();
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(
                kit::Button::secondary(
                    SharedString::from(format!("settings-{key}-cancel")),
                    if english { "Cancel" } else { "取消" },
                    t,
                )
                .h(t.control_h_md)
                .on_press(move |_, cx| {
                    let _ = e_no.update(cx, |this, cx| {
                        this.confirm_key = None;
                        cx.notify();
                    });
                }),
            )
            .child(
                kit::Button::danger(
                    SharedString::from(format!("settings-{key}-confirm")),
                    confirm_label.to_owned(),
                    t,
                )
                .h(t.control_h_md)
                .on_press(move |window, cx| {
                    let _ = e_yes.update(cx, |this, cx| {
                        this.confirm_key = None;
                        this.emit(command.clone(), window, cx);
                        cx.notify();
                    });
                }),
            )
            .into_any_element()
    } else {
        let e_ask = cx.entity().downgrade();
        let owned_key = key.to_owned();
        kit::Button::danger(
            SharedString::from(format!("settings-{key}")),
            ask_label.to_owned(),
            t,
        )
        .h(t.control_h_md)
        .disabled(disabled)
        .on_press(move |_, cx| {
            let _ = e_ask.update(cx, |this, cx| {
                this.confirm_key = Some(owned_key.clone());
                cx.notify();
            });
        })
        .into_any_element()
    };

    view.render_action_row(
        &format!("settings-{key}-row"),
        title,
        Some(desc),
        trailing,
        t,
    )
}
