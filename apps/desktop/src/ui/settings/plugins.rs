//! Plugins tab and subpages (`PluginPerms`, `PluginAdd`, `PluginDetail`).
//! Honest offline plugin management only — no fake online store or dev mode.

use super::{
    SettingsWindow,
    types::{Category, SettingsCommand, Subpage},
};
use crate::ui::kit::{self, BannerTone, ThemeTokens, form::toggle, icons};
use gpui::{
    AccessibleAction, AnyElement, Context, FontWeight, Role, SharedString, div, prelude::*, px,
};

pub(super) fn render_plugins_page(
    view: &SettingsWindow,
    chevron_right: &'static [u8],
    t: ThemeTokens,
    english: bool,
    cx: &Context<SettingsWindow>,
) -> Vec<AnyElement> {
    let snap = &view.state.plugins;
    let mut items = Vec::new();

    if let Some(status) = &snap.status {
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
                    "settings-plugins-status",
                    status.clone(),
                    BannerTone::Info,
                    t,
                ))
                .into_any_element(),
        );
    }

    if !snap.available {
        items.push(
            div()
                .w_full()
                .py(px(18.))
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(if english {
                    "Plugins are unavailable in privacy or safe mode windows."
                } else {
                    "隐私窗口或安全模式下无法管理插件。"
                })
                .into_any_element(),
        );
        return items;
    }

    // Toolbar matching `.tools` in `mock/index.html`.
    let total = snap.plugins.len();
    let error_count = snap
        .plugins
        .iter()
        .filter(|p| p.enabled && p.is_error)
        .count();
    let summary = if english {
        if error_count > 0 {
            format!("{total} installed, {error_count} need attention")
        } else {
            format!("{total} installed")
        }
    } else if error_count > 0 {
        format!("已安装 {total} 个，{error_count} 个出错")
    } else {
        format!("已安装 {total} 个")
    };

    let entity_perms = cx.entity().downgrade();
    let entity_add = cx.entity().downgrade();
    items.push(
        div()
            .w_full()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .mb(px(10.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(120.))
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(summary),
            )
            .child(
                kit::Button::secondary(
                    "settings-plugins-perms-btn",
                    if english {
                        "Permissions"
                    } else {
                        "权限总览"
                    },
                    t,
                )
                .h(t.control_h_md)
                .on_press(move |_, cx| {
                    let _ = entity_perms.update(cx, |this, cx| {
                        this.open_subpage(Category::Plugins, Some(Subpage::PluginPerms), cx);
                    });
                }),
            )
            .child(
                kit::Button::primary(
                    "settings-plugins-add-btn",
                    if english {
                        "Add plugin"
                    } else {
                        "添加插件"
                    },
                    t,
                )
                .h(t.control_h_md)
                .on_press(move |_, cx| {
                    let _ = entity_add.update(cx, |this, cx| {
                        this.open_subpage(Category::Plugins, Some(Subpage::PluginAdd), cx);
                    });
                }),
            )
            .into_any_element(),
    );

    if snap.plugins.is_empty() {
        items.push(
            div()
                .w_full()
                .py(px(16.))
                .border_b_1()
                .border_color(t.line)
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(if english {
                    "No plugins installed yet."
                } else {
                    "尚未安装任何插件。"
                })
                .into_any_element(),
        );
    } else {
        for (idx, plugin) in snap.plugins.iter().enumerate() {
            let pid_detail = plugin.id.clone();
            let pid_detail_ax = plugin.id.clone();
            let pid_toggle = plugin.id.clone();
            let name = plugin.name.clone();
            let enabled = plugin.enabled;
            let subtitle = if !enabled {
                if english {
                    "Disabled".to_owned()
                } else {
                    "已停用".to_owned()
                }
            } else if let Some(status) = &plugin.status_label {
                status.clone()
            } else {
                plugin.summary.clone()
            };
            let warn = enabled && plugin.is_error;
            let entity_open = cx.entity().downgrade();
            let entity_open_ax = entity_open.clone();
            let entity_toggle = entity_open.clone();
            let row_id = SharedString::from(format!("settings-plugin-{idx}"));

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
                            .aria_label(name.clone())
                            .aria_description(subtitle.clone())
                            .cursor_pointer()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .hover(move |s| s.text_color(t.accent))
                            .on_click(move |_, _, cx| {
                                let _ = entity_open.update(cx, |this, cx| {
                                    this.open_subpage(
                                        Category::Plugins,
                                        Some(Subpage::PluginDetail(pid_detail.clone())),
                                        cx,
                                    );
                                });
                            })
                            .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
                                let _ = entity_open_ax.update(cx, |this, cx| {
                                    this.open_subpage(
                                        Category::Plugins,
                                        Some(Subpage::PluginDetail(pid_detail_ax.clone())),
                                        cx,
                                    );
                                });
                            })
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .text_size(t.text_md)
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(t.text)
                                            .child(name.clone()),
                                    )
                                    .when(!plugin.version.is_empty(), |d| {
                                        d.child(
                                            div()
                                                .font_family(t.font_mono)
                                                .text_size(t.text_xs)
                                                .text_color(t.text_faint)
                                                .child(plugin.version.clone()),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(t.text_sm)
                                    .text_color(if warn { t.danger } else { t.text_dim })
                                    .child(subtitle),
                            ),
                    )
                    .child(toggle(
                        format!("settings-plugin-toggle-{idx}"),
                        if english {
                            format!("Enable {name}")
                        } else {
                            format!("启用{name}")
                        },
                        enabled,
                        None,
                        None,
                        t,
                        move |next, window, cx| {
                            let _ = entity_toggle.update(cx, |this, cx| {
                                this.emit(
                                    SettingsCommand::PluginToggle {
                                        id: pid_toggle.clone(),
                                        enabled: *next,
                                    },
                                    window,
                                    cx,
                                );
                            });
                        },
                    ))
                    .child(icons::render_bytes(chevron_right, px(12.), t.text_dim))
                    .into_any_element(),
            );
        }
    }

    // Plugin directory & rescan footer rows.
    items.push(view.render_section_heading(if english { "Management" } else { "管理" }, false, t));

    let entity_dir = cx.entity().downgrade();
    items.push(
        view.render_action_row(
            "settings-plugins-dir",
            if english {
                "Plugin directory"
            } else {
                "插件目录"
            },
            snap.dir_label.as_deref(),
            kit::Button::secondary(
                "settings-plugins-dir-btn",
                if english { "Reveal" } else { "显示位置" },
                t,
            )
            .h(t.control_h_md)
            .disabled(snap.dir_label.is_none())
            .on_press(move |window, cx| {
                let _ = entity_dir.update(cx, |this, cx| {
                    this.emit(SettingsCommand::PluginRevealDir, window, cx);
                });
            })
            .into_any_element(),
            t,
        ),
    );

    let entity_scan = cx.entity().downgrade();
    items.push(
        view.render_action_row(
            "settings-plugins-rescan",
            if english {
                "Rescan plugin directory"
            } else {
                "重新扫描插件目录"
            },
            Some(if english {
                "Refresh after adding verified packages manually"
            } else {
                "手动放入已核验插件包后使用"
            }),
            kit::Button::secondary(
                "settings-plugins-rescan-btn",
                if english { "Rescan" } else { "扫描" },
                t,
            )
            .h(t.control_h_md)
            .on_press(move |window, cx| {
                let _ = entity_scan.update(cx, |this, cx| {
                    this.emit(SettingsCommand::PluginRescan, window, cx);
                });
            })
            .into_any_element(),
            t,
        ),
    );

    items
}

pub(super) fn render_plugin_perms(
    view: &SettingsWindow,
    t: ThemeTokens,
    english: bool,
) -> Vec<AnyElement> {
    let audit = &view.state.plugins.audit;
    if audit.is_empty() {
        return vec![
            div()
                .w_full()
                .py(px(18.))
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(if english {
                    "No plugin permissions are currently granted."
                } else {
                    "当前没有已授权的插件权限。"
                })
                .into_any_element(),
        ];
    }
    audit
        .iter()
        .map(|group| {
            let title = if english {
                group.label_en.clone()
            } else {
                group.label_zh.clone()
            };
            let names = group
                .plugins
                .iter()
                .map(|(_, name)| name.as_str())
                .collect::<Vec<_>>()
                .join(if english { ", " } else { "、" });
            div()
                .w_full()
                .flex_none()
                .min_h(px(46.))
                .py(px(7.))
                .border_b_1()
                .border_color(t.line)
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(t.text_md)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .child(names),
                )
                .into_any_element()
        })
        .collect()
}

pub(super) fn render_plugin_add(
    view: &SettingsWindow,
    t: ThemeTokens,
    english: bool,
    cx: &Context<SettingsWindow>,
) -> Vec<AnyElement> {
    let bundled = &view.state.plugins.bundled;
    let mut items = Vec::new();

    if bundled.is_empty() {
        items.push(
            div()
                .w_full()
                .py(px(18.))
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(if english {
                    "Use \"Install from file\" to inspect and install a verified offline plugin package."
                } else {
                    "请使用上方「从文件安装」核验并安装离线插件包。"
                })
                .into_any_element(),
        );
    } else {
        for (idx, pkg) in bundled.iter().enumerate() {
            let pkg_id = pkg.id.clone();
            let entity = cx.entity().downgrade();
            let trailing = if pkg.installed {
                div()
                    .flex_none()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(if english { "Installed" } else { "已安装" })
                    .into_any_element()
            } else {
                kit::Button::secondary(
                    SharedString::from(format!("settings-bundled-install-{idx}")),
                    if english { "Install" } else { "安装" },
                    t,
                )
                .h(t.control_h_md)
                .on_press(move |window, cx| {
                    let _ = entity.update(cx, |this, cx| {
                        this.emit(
                            SettingsCommand::PluginInstallBundled(pkg_id.clone()),
                            window,
                            cx,
                        );
                    });
                })
                .into_any_element()
            };
            items.push(view.render_action_row(
                &format!("settings-bundled-{idx}"),
                &format!("{} {}", pkg.name, pkg.version),
                (!pkg.summary.is_empty()).then_some(pkg.summary.as_str()),
                trailing,
                t,
            ));
        }
    }

    items.push(
        div()
            .w_full()
            .pt(px(12.))
            .text_size(t.text_sm)
            .text_color(t.text_dim)
            .child(if english {
                "Permissions required by a package are shown for approval before installation."
            } else {
                "安装前会列出插件所需权限供确认。"
            })
            .into_any_element(),
    );

    items
}

pub(super) fn render_plugin_detail(
    view: &SettingsWindow,
    plugin_id: &str,
    t: ThemeTokens,
    english: bool,
    cx: &Context<SettingsWindow>,
) -> Vec<AnyElement> {
    let Some(plugin) = view
        .state
        .plugins
        .plugins
        .iter()
        .find(|p| p.id == plugin_id)
    else {
        return vec![
            div()
                .w_full()
                .py(px(18.))
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(if english {
                    "This plugin is no longer installed."
                } else {
                    "该插件已不在当前列表中。"
                })
                .into_any_element(),
        ];
    };

    let mut items = Vec::new();
    let pid_toggle = plugin.id.clone();
    let entity_toggle = cx.entity().downgrade();
    items.push(
        view.render_action_row(
            "settings-plugin-detail-enable",
            if english { "Enabled" } else { "启用" },
            Some(plugin.summary.as_str()),
            toggle(
                "settings-plugin-detail-switch",
                if english { "Enabled" } else { "启用" },
                plugin.enabled,
                None,
                None,
                t,
                move |next, window, cx| {
                    let _ = entity_toggle.update(cx, |this, cx| {
                        this.emit(
                            SettingsCommand::PluginToggle {
                                id: pid_toggle.clone(),
                                enabled: *next,
                            },
                            window,
                            cx,
                        );
                    });
                },
            )
            .into_any_element(),
            t,
        ),
    );

    items.push(view.render_section_heading(
        if english {
            "Permissions"
        } else {
            "可以使用"
        },
        false,
        t,
    ));
    if plugin.permissions.is_empty() {
        items.push(
            div()
                .w_full()
                .py(px(10.))
                .border_b_1()
                .border_color(t.line)
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(if english {
                    "No special permissions granted."
                } else {
                    "未授予特殊权限。"
                })
                .into_any_element(),
        );
    } else {
        for (idx, perm) in plugin.permissions.iter().enumerate() {
            let pid = plugin.id.clone();
            let cap = perm.capability.clone();
            let entity_rev = cx.entity().downgrade();
            let trailing = if perm.revocable {
                kit::Button::secondary(
                    SharedString::from(format!("settings-plugin-revoke-{idx}")),
                    if english { "Revoke" } else { "撤销" },
                    t,
                )
                .h(t.control_h_md)
                .on_press(move |window, cx| {
                    let _ = entity_rev.update(cx, |this, cx| {
                        this.emit(
                            SettingsCommand::PluginRevokePermission {
                                id: pid.clone(),
                                capability: cap.clone(),
                            },
                            window,
                            cx,
                        );
                    });
                })
                .into_any_element()
            } else {
                div().into_any_element()
            };
            items.push(view.render_action_row(
                &format!("settings-plugin-perm-{idx}"),
                if english {
                    &perm.label_en
                } else {
                    &perm.label_zh
                },
                None,
                trailing,
                t,
            ));
        }
    }

    items.push(view.render_section_heading(if english { "Management" } else { "管理" }, false, t));

    let pid_diag = plugin.id.clone();
    let entity_diag = cx.entity().downgrade();
    items.push(
        view.render_action_row(
            "settings-plugin-diag",
            if english {
                "Diagnostics"
            } else {
                "诊断信息"
            },
            Some(if english {
                "Copy version, interface, grants, and recent state summary"
            } else {
                "复制版本、接口、授权与最近状态摘要"
            }),
            kit::Button::secondary(
                "settings-plugin-diag-copy",
                if english { "Copy" } else { "复制" },
                t,
            )
            .h(t.control_h_md)
            .on_press(move |window, cx| {
                let _ = entity_diag.update(cx, |this, cx| {
                    this.emit(
                        SettingsCommand::PluginCopyDiagnostics(pid_diag.clone()),
                        window,
                        cx,
                    );
                });
            })
            .into_any_element(),
            t,
        ),
    );

    if plugin.can_uninstall {
        let key = format!("uninstall:{}", plugin.id);
        let confirming = view.confirm_key.as_deref() == Some(key.as_str());
        let pid_un = plugin.id.clone();
        let trailing = if confirming {
            let entity_yes = cx.entity().downgrade();
            let entity_no = entity_yes.clone();
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    kit::Button::secondary(
                        "settings-plugin-uninstall-cancel",
                        if english { "Cancel" } else { "取消" },
                        t,
                    )
                    .h(t.control_h_md)
                    .on_press(move |_, cx| {
                        let _ = entity_no.update(cx, |this, cx| {
                            this.confirm_key = None;
                            cx.notify();
                        });
                    }),
                )
                .child(
                    kit::Button::danger(
                        "settings-plugin-uninstall-confirm",
                        if english {
                            "Confirm uninstall"
                        } else {
                            "确认卸载"
                        },
                        t,
                    )
                    .h(t.control_h_md)
                    .on_press(move |window, cx| {
                        let _ = entity_yes.update(cx, |this, cx| {
                            this.confirm_key = None;
                            this.emit(SettingsCommand::PluginUninstall(pid_un.clone()), window, cx);
                            cx.notify();
                        });
                    }),
                )
                .into_any_element()
        } else {
            let entity_ask = cx.entity().downgrade();
            kit::Button::danger(
                "settings-plugin-uninstall",
                if english { "Uninstall" } else { "卸载" },
                t,
            )
            .h(t.control_h_md)
            .on_press(move |_, cx| {
                let _ = entity_ask.update(cx, |this, cx| {
                    this.confirm_key = Some(key.clone());
                    cx.notify();
                });
            })
            .into_any_element()
        };
        items.push(view.render_action_row(
            "settings-plugin-uninstall-row",
            if english {
                "Uninstall plugin"
            } else {
                "卸载插件"
            },
            Some(if english {
                "Removes the package and revokes its grants"
            } else {
                "移除插件包并撤销已授予权限"
            }),
            trailing,
            t,
        ));
    }

    items
}
