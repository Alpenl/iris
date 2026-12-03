//! Workspace presets management tab (switch, save new, update/delete custom)
//! and plugins management tab (rescan, reveal folder, enable/disable, source
//! provider creation, active media source actions, and permission pills).

use gpui::{
    AnyElement, App, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use iris_api::SourceManageAction;
use iris_api::v2::{Capability, source::SourceDescriptor};
use iris_core::preset::{PresetCaptureScope, WorkspacePreset};
use iris_plugin_host::{PluginInfo, PluginStatus, plugins_dir};

use super::super::WindowShell;
use super::super::kit::form::{chip_button, toggle};
use super::super::kit::{
    ButtonSize, ButtonVariant, badge_pill, bordered_button, button, hbetween, hstack, surface_card,
    vstack,
};
use super::super::state::BuiltinDialog;
use super::super::views::model_listener;
use crate::theme::{FONT_MONO, ThemeTokens};

fn render_preset_card(
    ix: usize,
    preset: WorkspacePreset,
    is_active: bool,
    confirm_delete: bool,
    key_badge: Option<SharedString>,
    t: ThemeTokens,
    model: &Entity<WindowShell>,
) -> AnyElement {
    let is_builtin = preset.builtin;
    let display_name = super::super::strings::presets::preset_name(&preset).to_string();
    let display_desc = super::super::strings::presets::preset_description(&preset).to_string();
    let (pid_apply, pid_update, pid_delete) = (preset.id.clone(), preset.id.clone(), preset.id);
    let del_key = format!("del-preset:{pid_delete}");
    let (has_layout, has_playback, has_plugins) = (
        preset.layout.is_some(),
        preset.playback.is_some(),
        preset.plugins.is_some(),
    );
    let update_scope = if has_layout || has_playback || has_plugins {
        PresetCaptureScope {
            layout: has_layout,
            playback: has_playback,
            plugins: has_plugins,
        }
    } else {
        PresetCaptureScope::default()
    };

    let buttons = hstack(5.)
        .flex_none()
        .child(
            chip_button(("preset-apply", ix), "应用", is_active, t)
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.activate_preset(&pid_apply, w, cx)
                })),
        )
        .when(!is_builtin, |d| {
            d.child(
                chip_button(("preset-update", ix), "更新", false, t).on_click(model_listener(
                    model,
                    move |this, _, w, cx| {
                        this.update_preset_from_current(&pid_update, update_scope, w, cx);
                    },
                )),
            )
            .child(
                button(
                    ("preset-del", ix),
                    if confirm_delete {
                        "再次点击确认"
                    } else {
                        "删除"
                    },
                    if confirm_delete {
                        ButtonVariant::Danger
                    } else {
                        ButtonVariant::Secondary
                    },
                    ButtonSize::Sm,
                    t,
                )
                .on_click(model_listener(model, move |this, _, w, cx| {
                    if this.confirm_destructive(del_key.clone(), cx) {
                        this.delete_custom_preset(&pid_delete, w, cx);
                    }
                })),
            )
        });

    surface_card(6., t)
        .border_color(if is_active { t.accent } else { t.line })
        .child(
            hbetween(8.)
                .child(
                    hstack(6.)
                        .flex_1()
                        .min_w(px(0.))
                        .child(
                            div()
                                .text_size(t.text_md)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .truncate()
                                .child(display_name),
                        )
                        .child(badge_pill(
                            if is_builtin { "内置" } else { "自定义" },
                            false,
                            t,
                        ))
                        .when(is_active, |d| d.child(badge_pill("当前使用", true, t)))
                        .when_some(key_badge, |d, kb| d.child(badge_pill(kb, false, t))),
                )
                .child(buttons),
        )
        .when(!display_desc.is_empty(), |d| {
            d.child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(display_desc),
            )
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(4.))
                .when(has_layout, |d| d.child(badge_pill("布局", false, t)))
                .when(has_playback, |d| d.child(badge_pill("播放策略", false, t)))
                .when(has_plugins, |d| d.child(badge_pill("插件组合", false, t))),
        )
        .into_any_element()
}

pub(super) fn settings_presets(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let presets = m.presets().list().to_vec();
    let active_id = m.settings().active_preset.clone();
    let cards: Vec<AnyElement> = presets
        .into_iter()
        .enumerate()
        .map(|(i, p)| {
            let is_active = p.id == active_id;
            let confirm_del = m.is_confirming(&format!("del-preset:{}", p.id));
            let kb = m.key_hint(&format!("preset:{}", p.id));
            render_preset_card(i, p, is_active, confirm_del, kb, t, model)
        })
        .collect();

    vstack(12.)
        .child(
            hbetween(10.)
                .pb(px(10.))
                .border_b_1()
                .border_color(t.line)
                .child(
                    vstack(2.)
                        .flex_1()
                        .min_w(px(0.))
                        .child(
                            div()
                                .text_size(t.text_md)
                                .text_color(t.text)
                                .child("工作区与场景预设"),
                        )
                        .child(
                            div()
                                .text_size(t.text_sm)
                                .text_color(t.text_faint)
                                .child("稀疏补丁仅修改预设声明字段，切回默认时自动还原个人基线"),
                        ),
                )
                .child(
                    bordered_button("save-new-preset-btn", "+ 保存为新预设…", true, t).on_click(
                        model_listener(model, |this, _, w, cx| {
                            this.open_builtin_dialog(
                                BuiltinDialog::SavePreset {
                                    scope: PresetCaptureScope::default(),
                                },
                                w,
                                cx,
                            );
                        }),
                    ),
                ),
        )
        .children(cards)
}

pub(super) fn settings_plugins(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let list = m.plugins().list();
    let active_sources: Vec<(String, SourceDescriptor)> = m
        .plugins()
        .media_sources()
        .into_iter()
        .map(|(pid, _, desc)| (pid.to_string(), desc.clone()))
        .collect();
    let dir = plugins_dir();
    let dir_text = dir
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "未知".into());
    let gh_installing = m.plugins().is_github_installing().is_some();
    let gh_checking = m.plugins().is_checking_github_updates();
    let has_github_plugins = list.iter().any(|info| {
        info.installed
            .as_ref()
            .or_else(|| info.binding.as_ref().map(|b| &b.installed))
            .is_some_and(|ins| ins.github.is_some())
    });

    let cards: Vec<AnyElement> = list
        .iter()
        .enumerate()
        .map(|(i, info)| {
            let plugin_sources: Vec<SourceDescriptor> = active_sources
                .iter()
                .filter(|(p, _)| p == &info.id)
                .map(|(_, d)| d.clone())
                .collect();
            render_plugin_card(model, m, i, info.clone(), plugin_sources, t)
        })
        .collect();

    vstack(12.)
        .child(
            hbetween(8.)
                .flex_wrap()
                .pb(px(10.))
                .border_b_1()
                .border_color(t.line)
                .child(
                    vstack(2.)
                        .flex_1()
                        .min_w(px(160.))
                        .child(
                            div()
                                .text_size(t.text_md)
                                .text_color(t.text)
                                .child("控制面、虚拟数据源与界面主题插件"),
                        )
                        .child(
                            div()
                                .font_family(FONT_MONO)
                                .text_size(t.text_xs)
                                .text_color(t.text_faint)
                                .truncate()
                                .child(dir_text),
                        ),
                )
                .child(
                    hstack(6.)
                        .flex_wrap()
                        .flex_none()
                        .child(
                            bordered_button(
                                "install-gh-plugin",
                                if gh_installing {
                                    "正在拉取…"
                                } else {
                                    "+ GitHub 安装…"
                                },
                                true,
                                t,
                            )
                            .on_click(model_listener(
                                model,
                                |this, _, w, cx| {
                                    this.open_builtin_dialog(
                                        BuiltinDialog::InstallGithubPlugin,
                                        w,
                                        cx,
                                    );
                                },
                            )),
                        )
                        .child(
                            bordered_button("install-plugin", "本地安装包", false, t).on_click(
                                model_listener(model, |this, _, _, cx| {
                                    this.choose_plugin_package(cx);
                                }),
                            ),
                        )
                        .when(has_github_plugins, |d| {
                            d.child(
                                bordered_button(
                                    "check-gh-plugins",
                                    if gh_checking {
                                        "检查中…"
                                    } else {
                                        "检查更新"
                                    },
                                    false,
                                    t,
                                )
                                .on_click(model_listener(
                                    model,
                                    |this, _, _, cx| {
                                        this.trigger_github_plugin_update_check(None, cx);
                                    },
                                )),
                            )
                        })
                        .child(
                            bordered_button("reload-plugins", "重新扫描", false, t).on_click(
                                model_listener(model, |this, _, _, cx| this.reload_plugins(cx)),
                            ),
                        )
                        .when_some(dir, |d, p| {
                            d.child(
                                bordered_button("open-plugins-dir", "打开插件目录", false, t)
                                    .on_click(move |_, _, cx| {
                                        let _ = std::fs::create_dir_all(&p);
                                        cx.reveal_path(&p);
                                    }),
                            )
                        }),
                ),
        )
        .children(cards)
}

fn render_plugin_card(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    i: usize,
    info: PluginInfo,
    plugin_sources: Vec<SourceDescriptor>,
    t: ThemeTokens,
) -> AnyElement {
    let pid = info.id.clone();
    let pid_toggle = pid.clone();
    let is_official = pid.to_ascii_lowercase().starts_with("iris.");
    let enabled = info.enabled;
    let manifest = info
        .binding
        .as_ref()
        .map(|b| b.manifest.as_ref())
        .or(info.manifest.as_deref());
    let installed_rec = info
        .installed
        .as_ref()
        .or_else(|| info.binding.as_ref().map(|b| &b.installed));
    let github_row = installed_rec
        .and_then(|ins| ins.github.as_deref())
        .map(|gh| {
            super::plugin_github::render_plugin_github_row(
                model,
                i,
                &pid,
                gh,
                m.plugins().github_card_state(&pid),
                t,
            )
        });
    let has_theme_spec = manifest.is_some_and(|m| m.theme.is_some() || m.chrome.is_some());
    // Plugins may only emit `HostCommand::SetTheme` at runtime; the granted capability is enough
    // to offer the global theme slot to them.
    let can_apply_theme = has_theme_spec
        || installed_rec.is_some_and(|ins| ins.grants.contains(&Capability::UiTheme));
    let source_tag = if is_official {
        "官方 Wasm"
    } else if manifest.is_some_and(|m| m.entry.is_none()) {
        "声明式主题"
    } else {
        "Wasm 沙箱"
    };
    let (status_text, status_error) = match &info.status {
        PluginStatus::Dormant => ("等待窗口".to_owned(), false),
        PluginStatus::Loading => ("加载中".to_owned(), false),
        PluginStatus::Ready => ("运行中".to_owned(), false),
        PluginStatus::Stopping => ("正在停止".to_owned(), false),
        PluginStatus::Disabled => ("已禁用".to_owned(), false),
        PluginStatus::Failed(error) => (
            format!("异常：{}", iris_app::error_code_label(*error)),
            true,
        ),
    };
    let provider = manifest.and_then(|m| m.source_provider.clone());
    let name = manifest.map_or_else(|| pid.clone(), |m| m.name.clone());
    let name_for_del = name.clone();
    let version = manifest.map_or_else(String::new, |m| m.version.clone());
    let description = manifest.map_or_else(String::new, |m| m.description.clone());
    let source_rows: Vec<AnyElement> = plugin_sources
        .into_iter()
        .enumerate()
        .map(|(si, src)| {
            let confirm_rm = m.is_confirming(&format!("rm-src:{pid}:{}", src.id));
            render_plugin_source_row(model, pid.clone(), si, enabled, confirm_rm, src, t)
        })
        .collect();
    let perm_pills = installed_rec
        .into_iter()
        .flat_map(|ins| ins.grants.iter().copied())
        .map(|perm| {
            let hi = matches!(
                perm,
                Capability::UiTheme | Capability::MediaSource | Capability::Secrets
            );
            badge_pill(super::super::strings::chrome::capability_label(perm), hi, t)
        });

    surface_card(6., t)
        .id(("plugin-card", i))
        .child(
            hbetween(10.)
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_size(t.text_md)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(name),
                        )
                        .child(
                            div()
                                .font_family(FONT_MONO)
                                .text_size(t.text_xs)
                                .text_color(t.text_faint)
                                .child(format!("v{}", version)),
                        )
                        .child(badge_pill(source_tag, false, t))
                        .when(can_apply_theme, |d| {
                            d.child(badge_pill("主题皮肤", true, t))
                        })
                        .child(
                            div()
                                .text_size(t.text_xs)
                                .text_color(if status_error { t.danger } else { t.text_faint })
                                .child(status_text),
                        ),
                )
                .child(
                    hstack(6.)
                        .when_some(provider.filter(|_| enabled), |d, sp| {
                            let (pid_add, cmd_id) = (pid.clone(), sp.add_command_id);
                            d.child(
                                chip_button(
                                    ("pl-prov-add", i),
                                    format!("+ 添加{}", sp.label),
                                    true,
                                    t,
                                )
                                .on_click(model_listener(
                                    model,
                                    move |this, _, w, cx| {
                                        this.invoke_plugin_command(&pid_add, &cmd_id, w, cx);
                                    },
                                )),
                            )
                        })
                        .when(can_apply_theme && enabled, |d| {
                            let theme = pid.clone();
                            let current = m.settings().theme_id == format!("plugin:{pid}");
                            let label = if current {
                                "当前主题"
                            } else {
                                "应用主题"
                            };
                            d.child(
                                chip_button(("plugin-theme", i), label, current, t).on_click(
                                    model_listener(model, move |this, _, _, cx| {
                                        let wb = this
                                            .app
                                            .workbench_mut()
                                            .set_theme_id(&format!("plugin:{theme}"));
                                        this.apply_workbench_changes(wb, None, cx);
                                    }),
                                ),
                            )
                        })
                        .when(
                            !is_official && !matches!(info.status, PluginStatus::Stopping),
                            |d| {
                                let pid_del = pid.clone();
                                d.child(chip_button(("plugin-del", i), "删除", false, t).on_click(
                                    model_listener(model, move |this, _, w, cx| {
                                        this.open_builtin_dialog(
                                            BuiltinDialog::ConfirmUninstallPlugin {
                                                plugin_id: pid_del.clone(),
                                                plugin_name: name_for_del.clone(),
                                                keep_data: true,
                                            },
                                            w,
                                            cx,
                                        );
                                    }),
                                ))
                            },
                        )
                        .child(toggle(
                            ("plugin-toggle", i),
                            enabled,
                            t,
                            model_listener(model, move |this, _, _, cx| {
                                this.toggle_plugin_enabled(&pid_toggle, !enabled, cx);
                            }),
                        )),
                ),
        )
        .when(!description.is_empty(), |d| {
            d.child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(description),
            )
        })
        .when_some(github_row, |d, row| d.child(row))
        .when(!source_rows.is_empty(), |d| {
            d.child(vstack(4.).children(source_rows))
        })
        .child(div().flex().flex_wrap().gap(px(4.)).children(perm_pills))
        .into_any_element()
}

fn render_plugin_source_row(
    model: &Entity<WindowShell>,
    pid: String,
    row_ix: usize,
    enabled: bool,
    confirm_rm: bool,
    src: SourceDescriptor,
    t: ThemeTokens,
) -> AnyElement {
    let (pid_s, sid_s) = (pid.clone(), src.id.clone());
    let (pid_cfg, sid_cfg) = (pid.clone(), src.id.clone());
    let (pid_rm, sid_rm) = (pid.clone(), src.id.clone());
    let auth_id = plugin_source_row_id("pl-src-auth", &pid, row_ix);
    let cfg_id = plugin_source_row_id("pl-src-cfg", &pid, row_ix);
    let rm_id = plugin_source_row_id("pl-src-rm", &pid, row_ix);
    let open_id = plugin_source_row_id("pl-src-open", &pid, row_ix);
    let rm_key = format!("rm-src:{pid}:{}", src.id);
    let auth_cmd = src.auth_command_id;

    hbetween(8.)
        .px(px(8.))
        .py(px(5.))
        .rounded(t.radius_sm)
        .bg(t.panel)
        .border_1()
        .border_color(t.line)
        .child(
            hstack(6.)
                .min_w(px(0.))
                .child(badge_pill("数据源", true, t))
                .child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text)
                        .truncate()
                        .child(src.name),
                )
                .when(src.supports_search, |el| {
                    el.child(badge_pill("支持搜索", false, t))
                }),
        )
        .when(enabled, |el| {
            el.child(
                hstack(5.)
                    .flex_none()
                    .when_some(auth_cmd.filter(|_| src.requires_auth), |row, cmd_id| {
                        let pid_auth = pid_s.clone();
                        row.child(
                            chip_button(auth_id, "登录", true, t).on_click(model_listener(
                                model,
                                move |this, _, w, cx| {
                                    this.invoke_plugin_command(&pid_auth, &cmd_id, w, cx);
                                },
                            )),
                        )
                    })
                    .when(src.configurable, |row| {
                        row.child(
                            chip_button(cfg_id, "配置", false, t).on_click(model_listener(
                                model,
                                move |this, _, w, cx| {
                                    this.manage_plugin_source(
                                        &pid_cfg,
                                        &sid_cfg,
                                        SourceManageAction::Configure,
                                        w,
                                        cx,
                                    );
                                },
                            )),
                        )
                    })
                    .when(src.removable, |row| {
                        row.child(
                            button(
                                rm_id,
                                if confirm_rm {
                                    "再次点击确认"
                                } else {
                                    "移除"
                                },
                                if confirm_rm {
                                    ButtonVariant::Danger
                                } else {
                                    ButtonVariant::Secondary
                                },
                                ButtonSize::Sm,
                                t,
                            )
                            .on_click(model_listener(
                                model,
                                move |this, _, w, cx| {
                                    if this.confirm_destructive(rm_key.clone(), cx) {
                                        this.manage_plugin_source(
                                            &pid_rm,
                                            &sid_rm,
                                            SourceManageAction::Remove,
                                            w,
                                            cx,
                                        );
                                    }
                                },
                            )),
                        )
                    })
                    .child(
                        chip_button(open_id, "浏览", false, t).on_click(model_listener(
                            model,
                            move |this, _, w, cx| {
                                this.overlays.settings_open = false;
                                this.focus.focus(w);
                                this.notify_ui(cx);
                                this.browse_plugin_source(&pid_s, &sid_s, None, None, None, cx);
                            },
                        )),
                    ),
            )
        })
        .into_any_element()
}

fn plugin_source_row_id(kind: &str, pid: &str, row_ix: usize) -> SharedString {
    SharedString::from(format!("{kind}:{}:{pid}:{row_ix}", pid.len()))
}

#[cfg(test)]
mod tests {
    use super::plugin_source_row_id;

    #[test]
    fn plugin_source_row_ids_do_not_collide_across_plugins() {
        let a0 = plugin_source_row_id("pl-src-open", "iris.webdav", 0);
        let b0 = plugin_source_row_id("pl-src-open", "community.baidupan", 0);
        let c0 = plugin_source_row_id("pl-src-open", "a:b", 0);
        let d0 = plugin_source_row_id("pl-src-open", "a", 0);
        assert_ne!(a0, b0);
        assert_ne!(c0, d0);
        assert_ne!(
            plugin_source_row_id("pl-src-open", "iris.webdav", 0),
            plugin_source_row_id("pl-src-open", "iris.webdav", 1)
        );
    }
}
