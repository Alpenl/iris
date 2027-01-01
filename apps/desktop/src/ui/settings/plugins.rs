//! Plugins tab and subpages (`PluginPerms`, `PluginAdd`, `PluginDetail`).
//! Honest offline plugin management only — no fake online store or dev mode.

use super::{
    ConfirmSpec, SettingsWindow, cmd_button, confirm_buttons, muted_note, on_activate, status_box,
    styled_button, tr,
    types::{Category, SettingsCommand, Subpage},
};
use crate::ui::kit::{ButtonVariant, ThemeTokens, form::toggle, icons};
use gpui::{AnyElement, Context, Role, SharedString, div, prelude::*, px};

fn plugin_toggle(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    plugin_id: String,
    enabled: bool,
    t: ThemeTokens,
    cx: &Context<SettingsWindow>,
) -> AnyElement {
    let entity = cx.entity().downgrade();
    toggle(
        id.into(),
        label,
        enabled,
        None,
        None,
        t,
        move |next, window, cx| {
            let _ = entity.update(cx, |this, cx| {
                this.emit(
                    SettingsCommand::PluginToggle {
                        id: plugin_id.clone(),
                        enabled: *next,
                    },
                    window,
                    cx,
                );
            });
        },
    )
    .into_any_element()
}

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
        items.push(status_box(
            "settings-plugins-status",
            status.clone(),
            12.,
            10.,
            4.,
            t,
        ));
    }

    if !snap.available {
        items.push(muted_note(
            tr(
                english,
                "隐私窗口或安全模式下无法管理插件。",
                "Plugins are unavailable in privacy or safe mode windows.",
            ),
            18.,
            t,
        ));
        return items;
    }

    let total = snap.plugins.len();
    let error_count = snap
        .plugins
        .iter()
        .filter(|p| p.enabled && p.is_error)
        .count();
    let summary = match (english, error_count > 0) {
        (true, true) => format!("{total} installed, {error_count} need attention"),
        (true, false) => format!("{total} installed"),
        (false, true) => format!("已安装 {total} 个，{error_count} 个出错"),
        (false, false) => format!("已安装 {total} 个"),
    };

    let subpage_btn = |id: &'static str, label, variant, subpage: Subpage| {
        let entity = cx.entity().downgrade();
        styled_button(id, label, variant, t)
            .h(t.control_h_md)
            .on_press(move |_, cx| {
                let _ = entity.update(cx, |this, cx| {
                    this.open_subpage(Category::Plugins, Some(subpage.clone()), cx);
                });
            })
    };
    items.push(
        div()
            .w_full()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .mb(px(16.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(120.))
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(summary),
            )
            .child(subpage_btn(
                "settings-plugins-perms-btn",
                tr(english, "权限总览", "Permissions"),
                ButtonVariant::Secondary,
                Subpage::PluginPerms,
            ))
            .child(subpage_btn(
                "settings-plugins-add-btn",
                tr(english, "添加插件", "Add plugin"),
                ButtonVariant::Primary,
                Subpage::PluginAdd,
            ))
            .into_any_element(),
    );

    if snap.plugins.is_empty() {
        items.push(muted_note(
            tr(english, "尚未安装任何插件。", "No plugins installed yet."),
            16.,
            t,
        ));
    } else {
        for (idx, plugin) in snap.plugins.iter().enumerate() {
            let pid_detail = plugin.id.clone();
            let name = plugin.name.clone();
            let enabled = plugin.enabled;
            let subtitle = if !enabled {
                tr(english, "已停用", "Disabled").to_owned()
            } else {
                plugin
                    .status_label
                    .clone()
                    .unwrap_or_else(|| plugin.summary.clone())
            };
            let warn = enabled && plugin.is_error;
            let entity_open = cx.entity().downgrade();
            let row_id = SharedString::from(format!("settings-plugin-{idx}"));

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
                                .aria_label(name.clone())
                                .aria_description(subtitle.clone())
                                .cursor_pointer()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .hover(move |s| s.text_color(t.accent)),
                            move |_, cx| {
                                let _ = entity_open.update(cx, |this, cx| {
                                    this.open_subpage(
                                        Category::Plugins,
                                        Some(Subpage::PluginDetail(pid_detail.clone())),
                                        cx,
                                    );
                                });
                            },
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .text_size(t.text_md)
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
                    .child(plugin_toggle(
                        format!("settings-plugin-toggle-{idx}"),
                        if english {
                            format!("Enable {name}")
                        } else {
                            format!("启用{name}")
                        },
                        plugin.id.clone(),
                        enabled,
                        t,
                        cx,
                    ))
                    .child(icons::render_bytes(chevron_right, px(12.), t.text_dim))
                    .into_any_element(),
            );
        }
    }

    items.push(view.render_section_heading(tr(english, "管理", "Management"), false, t));
    items.push(
        view.render_action_row(
            "settings-plugins-dir",
            tr(english, "插件目录", "Plugin directory"),
            snap.dir_label.as_deref(),
            cmd_button(
                "settings-plugins-dir-btn",
                tr(english, "显示位置", "Reveal"),
                ButtonVariant::Secondary,
                snap.dir_label.is_none(),
                SettingsCommand::PluginRevealDir,
                t,
                cx,
            )
            .into_any_element(),
            t,
        ),
    );
    items.push(
        view.render_action_row(
            "settings-plugins-rescan",
            tr(english, "重新扫描插件目录", "Rescan plugin directory"),
            Some(tr(
                english,
                "手动放入已核验插件包后使用",
                "Refresh after adding verified packages manually",
            )),
            cmd_button(
                "settings-plugins-rescan-btn",
                tr(english, "扫描", "Rescan"),
                ButtonVariant::Secondary,
                false,
                SettingsCommand::PluginRescan,
                t,
                cx,
            )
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
        return vec![muted_note(
            tr(
                english,
                "当前没有已授权的插件权限。",
                "No plugin permissions are currently granted.",
            ),
            18.,
            t,
        )];
    }
    audit
        .iter()
        .map(|group| {
            let title = tr(english, &group.label_zh, &group.label_en).to_owned();
            let names = group
                .plugins
                .iter()
                .map(|(_, name)| name.as_str())
                .collect::<Vec<_>>()
                .join(tr(english, "、", ", "));
            div()
                .w_full()
                .flex_none()
                .min_h(px(40.))
                .py(px(8.))
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(2.))
                .child(div().text_size(t.text_md).text_color(t.text).child(title))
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
        items.push(muted_note(
            tr(
                english,
                "请使用上方「从文件安装」核验并安装离线插件包。",
                "Use \"Install from file\" to inspect and install a verified offline plugin package.",
            ),
            18.,
            t,
        ));
    } else {
        for (idx, pkg) in bundled.iter().enumerate() {
            let trailing = if pkg.installed {
                div()
                    .flex_none()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(tr(english, "已安装", "Installed"))
                    .into_any_element()
            } else {
                cmd_button(
                    SharedString::from(format!("settings-bundled-install-{idx}")),
                    tr(english, "安装", "Install"),
                    ButtonVariant::Secondary,
                    false,
                    SettingsCommand::PluginInstallBundled(pkg.id.clone()),
                    t,
                    cx,
                )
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

    items.push(muted_note(
        tr(
            english,
            "安装前会列出插件所需权限供确认。",
            "Permissions required by a package are shown for approval before installation.",
        ),
        12.,
        t,
    ));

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
        return vec![muted_note(
            tr(
                english,
                "该插件已不在当前列表中。",
                "This plugin is no longer installed.",
            ),
            18.,
            t,
        )];
    };

    let mut items = Vec::new();
    let en_label = tr(english, "启用", "Enabled");
    items.push(view.render_action_row(
        "settings-plugin-detail-enable",
        en_label,
        Some(plugin.summary.as_str()),
        plugin_toggle(
            "settings-plugin-detail-switch",
            en_label,
            plugin.id.clone(),
            plugin.enabled,
            t,
            cx,
        ),
        t,
    ));

    items.push(view.render_section_heading(tr(english, "可以使用", "Permissions"), false, t));
    if plugin.permissions.is_empty() {
        items.push(muted_note(
            tr(
                english,
                "未授予特殊权限。",
                "No special permissions granted.",
            ),
            10.,
            t,
        ));
    } else {
        for (idx, perm) in plugin.permissions.iter().enumerate() {
            let trailing = if perm.revocable {
                cmd_button(
                    SharedString::from(format!("settings-plugin-revoke-{idx}")),
                    tr(english, "撤销", "Revoke"),
                    ButtonVariant::Secondary,
                    false,
                    SettingsCommand::PluginRevokePermission {
                        id: plugin.id.clone(),
                        capability: perm.capability.clone(),
                    },
                    t,
                    cx,
                )
                .into_any_element()
            } else {
                div().into_any_element()
            };
            items.push(view.render_action_row(
                &format!("settings-plugin-perm-{idx}"),
                tr(english, &perm.label_zh, &perm.label_en),
                None,
                trailing,
                t,
            ));
        }
    }

    items.push(view.render_section_heading(tr(english, "管理", "Management"), false, t));
    items.push(
        view.render_action_row(
            "settings-plugin-diag",
            tr(english, "诊断信息", "Diagnostics"),
            Some(tr(
                english,
                "复制版本、接口、授权与最近状态摘要",
                "Copy version, interface, grants, and recent state summary",
            )),
            cmd_button(
                "settings-plugin-diag-copy",
                tr(english, "复制", "Copy"),
                ButtonVariant::Secondary,
                false,
                SettingsCommand::PluginCopyDiagnostics(plugin.id.clone()),
                t,
                cx,
            )
            .into_any_element(),
            t,
        ),
    );

    if plugin.can_uninstall {
        let trailing = confirm_buttons(
            view,
            ConfirmSpec {
                key: format!("uninstall:{}", plugin.id),
                ask_id: "settings-plugin-uninstall".into(),
                cancel_id: "settings-plugin-uninstall-cancel".into(),
                confirm_id: "settings-plugin-uninstall-confirm".into(),
                ask_label: tr(english, "卸载", "Uninstall"),
                confirm_label: tr(english, "确认卸载", "Confirm uninstall"),
                ask_variant: ButtonVariant::Danger,
                disabled: false,
                gap: 8.,
                command: SettingsCommand::PluginUninstall(plugin.id.clone()),
            },
            t,
            english,
            cx,
        );
        items.push(view.render_action_row(
            "settings-plugin-uninstall-row",
            tr(english, "卸载插件", "Uninstall plugin"),
            Some(tr(
                english,
                "移除插件包并撤销已授予权限",
                "Removes the package and revokes its grants",
            )),
            trailing,
            t,
        ));
    }

    items
}
