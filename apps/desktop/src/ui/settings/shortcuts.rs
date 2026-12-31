//! Shortcuts tab: searchable keymap editor, scheme/scope switchers, modified
//! filter, inline key recorder, conflict swap banner, per-row reset, reset-all
//! confirmation, and JSON import/export.

use super::{SettingsWindow, types::SettingsCommand};
use crate::ui::kit::{
    self, BannerTone, Glyph, IconSize, ThemeTokens,
    form::{segmented_bar, style_segment},
    icons,
};
use gpui::{
    AccessibleAction, AnyElement, Context, FontWeight, KeyDownEvent, MouseButton, Role,
    SharedString, Window, div, prelude::*, px,
};

pub(super) fn handle_recorder_key(
    view: &mut SettingsWindow,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> bool {
    let Some(target_id) = view.recording_shortcut.clone() else {
        return false;
    };
    let key = event.keystroke.key.as_str();
    // Ignore bare modifier presses and Tab so keyboard navigation still works.
    if matches!(
        key,
        "shift" | "control" | "alt" | "platform" | "super" | "meta" | "fn" | "tab"
    ) {
        return false;
    }
    if key == "escape" {
        view.recording_shortcut = None;
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
        return true;
    }
    let mods = event.keystroke.modifiers;
    view.recording_shortcut = None;
    view.emit(
        SettingsCommand::ShortcutRecord {
            id: target_id,
            ctrl: mods.control,
            alt: mods.alt,
            shift: mods.shift,
            platform: mods.platform,
            key: key.to_owned(),
        },
        window,
        cx,
    );
    window.prevent_default();
    cx.stop_propagation();
    cx.notify();
    true
}

pub(super) fn render_shortcuts_page(
    view: &SettingsWindow,
    t: ThemeTokens,
    english: bool,
    window: &Window,
    cx: &Context<SettingsWindow>,
) -> Vec<AnyElement> {
    let snap = &view.state.shortcuts;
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
                    "settings-shortcuts-status",
                    status.clone(),
                    BannerTone::Info,
                    t,
                ))
                .into_any_element(),
        );
    }

    // Tools bar: search box + "只看改过的 N" + Import / Export / Reset all.
    let search_focused = view.shortcut_search.read(cx).focus.is_focused(window);
    let show_ph = {
        let d = &view.shortcut_search.read(cx).draft;
        d.text.is_empty() && d.mark.is_none()
    };
    let entity_mod = cx.entity().downgrade();
    let entity_imp = entity_mod.clone();
    let entity_exp = entity_mod.clone();
    let only_modified = view.shortcuts_only_modified;
    let modified_label = if english {
        format!("Modified only {}", snap.modified_count)
    } else {
        format!("只看改过的 {}", snap.modified_count)
    };

    let confirm_reset_all = view.confirm_key.as_deref() == Some("shortcuts-reset-all");
    let reset_all_el: AnyElement = if confirm_reset_all {
        let e_yes = cx.entity().downgrade();
        let e_no = e_yes.clone();
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(
                kit::Button::secondary(
                    "settings-shortcuts-reset-all-cancel",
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
                    "settings-shortcuts-reset-all-confirm",
                    if english { "Confirm" } else { "确认恢复" },
                    t,
                )
                .h(t.control_h_md)
                .on_press(move |window, cx| {
                    let _ = e_yes.update(cx, |this, cx| {
                        this.confirm_key = None;
                        this.emit(SettingsCommand::ShortcutResetAll, window, cx);
                        cx.notify();
                    });
                }),
            )
            .into_any_element()
    } else {
        let e_ask = cx.entity().downgrade();
        kit::Button::secondary(
            "settings-shortcuts-reset-all",
            if english {
                "Reset all"
            } else {
                "恢复全部默认"
            },
            t,
        )
        .h(t.control_h_md)
        .disabled(snap.modified_count == 0)
        .on_press(move |_, cx| {
            let _ = e_ask.update(cx, |this, cx| {
                this.confirm_key = Some("shortcuts-reset-all".into());
                cx.notify();
            });
        })
        .into_any_element()
    };

    items.push(
        div()
            .w_full()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .mb(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(180.))
                    .min_h(px(30.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .bg(t.bg)
                    .border_1()
                    .border_color(if search_focused {
                        t.accent
                    } else {
                        t.line_strong
                    })
                    .child(icons::render(Glyph::Search, IconSize::Sm, t.text_dim, t))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w(px(0.))
                            .when(show_ph, |d| {
                                d.child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .bottom_0()
                                        .left_0()
                                        .right_0()
                                        .flex()
                                        .items_center()
                                        .text_size(t.text_sm)
                                        .text_color(t.text_dim)
                                        .child(if english {
                                            "Search name or key"
                                        } else {
                                            "搜索名称或按键"
                                        }),
                                )
                            })
                            .child(view.shortcut_search.clone()),
                    ),
            )
            .child(
                kit::Button::secondary("settings-shortcuts-modified", modified_label, t)
                    .h(t.control_h_md)
                    .toggled(only_modified)
                    .on_press(move |_, cx| {
                        let _ = entity_mod.update(cx, |this, cx| {
                            this.shortcuts_only_modified = !this.shortcuts_only_modified;
                            cx.notify();
                        });
                    }),
            )
            .child(
                kit::Button::secondary(
                    "settings-shortcuts-import",
                    if english { "Import" } else { "导入" },
                    t,
                )
                .h(t.control_h_md)
                .on_press(move |window, cx| {
                    let _ = entity_imp.update(cx, |this, cx| {
                        this.emit(SettingsCommand::ShortcutImport, window, cx);
                    });
                }),
            )
            .child(
                kit::Button::secondary(
                    "settings-shortcuts-export",
                    if english { "Export" } else { "导出" },
                    t,
                )
                .h(t.control_h_md)
                .on_press(move |window, cx| {
                    let _ = entity_exp.update(cx, |this, cx| {
                        this.emit(SettingsCommand::ShortcutExport, window, cx);
                    });
                }),
            )
            .child(reset_all_el)
            .into_any_element(),
    );

    // Scheme selector row.
    if !snap.schemes.is_empty() {
        let entity_sc = cx.entity().downgrade();
        let control = segmented_bar(t)
            .id("settings-shortcut-schemes")
            .flex_none()
            .role(Role::Group)
            .aria_label(if english {
                "Keymap scheme"
            } else {
                "按键方案"
            })
            .children(snap.schemes.iter().enumerate().map(|(i, (id, zh, en))| {
                let active = *id == snap.scheme;
                let label = if english { en.clone() } else { zh.clone() };
                let sid = id.clone();
                let sid_ax = id.clone();
                let e1 = entity_sc.clone();
                let e2 = entity_sc.clone();
                let seg_id = SharedString::from(format!("settings-scheme-{i}"));
                let base = div()
                    .id(seg_id.clone())
                    .accessibility_id(seg_id)
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .aria_selected(active)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        if !active {
                            let _ = e1.update(cx, |this, cx| {
                                this.emit(SettingsCommand::ShortcutScheme(sid.clone()), window, cx);
                            });
                        }
                    })
                    .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                        if !active {
                            let _ = e2.update(cx, |this, cx| {
                                this.emit(
                                    SettingsCommand::ShortcutScheme(sid_ax.clone()),
                                    window,
                                    cx,
                                );
                            });
                        }
                    })
                    .child(label);
                style_segment(base, i, active, false, t)
                    .flex_none()
                    .h(t.control_h_md)
                    .px(px(11.))
            }))
            .into_any_element();
        items.push(view.render_action_row(
            "settings-shortcuts-scheme-row",
            if english {
                "Keymap scheme"
            } else {
                "按键方案"
            },
            None,
            control,
            t,
        ));
    }

    // Content scope switcher row.
    if !snap.scopes.is_empty() {
        let entity_scope = cx.entity().downgrade();
        let control = segmented_bar(t)
            .id("settings-shortcut-scopes")
            .flex_none()
            .role(Role::Group)
            .aria_label(if english {
                "Content scope"
            } else {
                "适用范围"
            })
            .children(snap.scopes.iter().enumerate().map(|(i, (id, zh, en))| {
                let active = *id == snap.scope;
                let label = if english { en.clone() } else { zh.clone() };
                let sid = id.clone();
                let sid_ax = id.clone();
                let e1 = entity_scope.clone();
                let e2 = entity_scope.clone();
                let seg_id = SharedString::from(format!("settings-scope-{i}"));
                let base = div()
                    .id(seg_id.clone())
                    .accessibility_id(seg_id)
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .aria_selected(active)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| {
                        if !active {
                            let _ = e1.update(cx, |this, cx| {
                                this.emit(SettingsCommand::ShortcutScope(sid.clone()), window, cx);
                            });
                        }
                    })
                    .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                        if !active {
                            let _ = e2.update(cx, |this, cx| {
                                this.emit(
                                    SettingsCommand::ShortcutScope(sid_ax.clone()),
                                    window,
                                    cx,
                                );
                            });
                        }
                    })
                    .child(label);
                style_segment(base, i, active, false, t)
                    .flex_none()
                    .h(t.control_h_md)
                    .px(px(10.))
            }))
            .into_any_element();
        items.push(view.render_action_row(
            "settings-shortcuts-scope-row",
            if english {
                "Content scope"
            } else {
                "适用范围"
            },
            None,
            control,
            t,
        ));
    }

    items.push(
        div()
            .w_full()
            .flex_none()
            .pt(px(8.))
            .text_size(t.text_sm)
            .text_color(t.text_dim)
            .child(if snap.persisted {
                if english {
                    "Scheme and custom bindings are saved to your profile automatically."
                } else {
                    "按键方案与自定义绑定会自动保存到当前资料。"
                }
            } else if english {
                "Privacy or temporary window: shortcut changes apply to this window only."
            } else {
                "当前为隐私或临时窗口，快捷键更改仅在本次窗口内生效。"
            })
            .into_any_element(),
    );

    // Filter rows by query and modified-only toggle.
    let needle = view.shortcut_query.trim().to_lowercase();
    let mut last_group: Option<String> = None;
    let mut shown = 0usize;

    for (idx, row) in snap.rows.iter().enumerate() {
        if only_modified && !row.customized {
            continue;
        }
        if !needle.is_empty() {
            let joined_keys = row.keys.join(" ").to_lowercase();
            let hay_zh = row.label_zh.to_lowercase();
            let hay_en = row.label_en.to_lowercase();
            if !hay_zh.contains(&needle)
                && !hay_en.contains(&needle)
                && !joined_keys.contains(&needle)
            {
                continue;
            }
        }
        shown += 1;

        let group_label = if english {
            &row.group_en
        } else {
            &row.group_zh
        };
        if last_group.as_deref() != Some(group_label.as_str()) {
            last_group = Some(group_label.clone());
            items.push(
                div()
                    .w_full()
                    .flex_none()
                    .mt(px(18.))
                    .mb(px(4.))
                    .text_size(t.text_sm)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text_dim)
                    .child(group_label.clone())
                    .into_any_element(),
            );
        }

        let label = if english {
            row.label_en.clone()
        } else {
            row.label_zh.clone()
        };
        let is_rec = view.recording_shortcut.as_deref() == Some(row.id.as_str());
        let conflict = snap.conflict.as_ref().filter(|c| c.target_id == row.id);

        let right: AnyElement = if conflict.is_some() {
            let e_swap = cx.entity().downgrade();
            let e_cancel = e_swap.clone();
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    kit::Button::secondary(
                        SharedString::from(format!("settings-key-swap-{idx}")),
                        if english {
                            "Use here"
                        } else {
                            "改用到这里"
                        },
                        t,
                    )
                    .h(t.control_h_md)
                    .on_press(move |window, cx| {
                        let _ = e_swap.update(cx, |this, cx| {
                            this.emit(SettingsCommand::ShortcutApplyConflict, window, cx);
                        });
                    }),
                )
                .child(
                    kit::Button::ghost(
                        SharedString::from(format!("settings-key-cancel-{idx}")),
                        if english { "Cancel" } else { "取消" },
                        t,
                    )
                    .h(t.control_h_md)
                    .on_press(move |window, cx| {
                        let _ = e_cancel.update(cx, |this, cx| {
                            this.emit(SettingsCommand::ShortcutCancelConflict, window, cx);
                        });
                    }),
                )
                .into_any_element()
        } else {
            let reset_btn = row.customized.then(|| {
                let rid = row.id.clone();
                let e_reset = cx.entity().downgrade();
                kit::Button::ghost(
                    SharedString::from(format!("settings-key-reset-{idx}")),
                    if english { "Reset" } else { "恢复默认" },
                    t,
                )
                .h(t.control_h_md)
                .on_press(move |window, cx| {
                    let _ = e_reset.update(cx, |this, cx| {
                        this.emit(SettingsCommand::ShortcutReset(rid.clone()), window, cx);
                    });
                })
            });

            let rec_id = row.id.clone();
            let rec_id_ax = row.id.clone();
            let e_rec = cx.entity().downgrade();
            let e_rec_ax = e_rec.clone();
            let kbd_text = if is_rec {
                if english {
                    "Press new key".to_owned()
                } else {
                    "按下新按键".to_owned()
                }
            } else if row.keys.is_empty() {
                if english {
                    "Unassigned".to_owned()
                } else {
                    "未设置".to_owned()
                }
            } else {
                row.keys.join(" / ")
            };
            let btn_id = SharedString::from(format!("settings-key-rec-{idx}"));
            let key_btn = div()
                .id(btn_id.clone())
                .accessibility_id(btn_id)
                .role(Role::Button)
                .aria_label(if english {
                    format!("Change shortcut for {label}")
                } else {
                    format!("修改{label}的快捷键")
                })
                .cursor_pointer()
                .min_w(px(32.))
                .h(px(26.))
                .px(px(8.))
                .flex()
                .items_center()
                .justify_center()
                .bg(t.bg)
                .border_1()
                .border_color(if is_rec { t.accent } else { t.line_strong })
                .font_family(t.font_mono)
                .text_size(t.text_sm)
                .text_color(if !is_rec && row.keys.is_empty() {
                    t.text_dim
                } else {
                    t.text
                })
                .hover(move |s| s.bg(t.hover))
                .focus_visible(move |s| s.border_color(t.accent))
                .on_click(move |_, _, cx| {
                    let _ = e_rec.update(cx, |this, cx| {
                        this.recording_shortcut =
                            if this.recording_shortcut.as_deref() == Some(rec_id.as_str()) {
                                None
                            } else {
                                Some(rec_id.clone())
                            };
                        cx.notify();
                    });
                })
                .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
                    let _ = e_rec_ax.update(cx, |this, cx| {
                        this.recording_shortcut =
                            if this.recording_shortcut.as_deref() == Some(rec_id_ax.as_str()) {
                                None
                            } else {
                                Some(rec_id_ax.clone())
                            };
                        cx.notify();
                    });
                })
                .child(kbd_text);

            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .children(reset_btn)
                .child(key_btn)
                .into_any_element()
        };

        items.push(
            div()
                .w_full()
                .flex_none()
                .min_h(px(40.))
                .py(px(6.))
                .border_b_1()
                .border_color(t.line)
                .flex()
                .items_center()
                .gap(px(12.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(t.text_md)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(label),
                        )
                        .when_some(conflict, |d, c| {
                            let msg = if english {
                                format!(
                                    "{} is already used by \"{}\"",
                                    c.conflict_key, c.displaced_label
                                )
                            } else {
                                format!("{} 已用于「{}」", c.conflict_key, c.displaced_label)
                            };
                            d.child(div().text_size(t.text_sm).text_color(t.danger).child(msg))
                        }),
                )
                .child(right)
                .into_any_element(),
        );
    }

    if shown == 0 {
        items.push(
            div()
                .w_full()
                .py(px(24.))
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(if english {
                    "No matching shortcuts"
                } else {
                    "没有符合的快捷键"
                })
                .into_any_element(),
        );
    }

    items
}
