//! Shortcuts tab: searchable keymap editor, scheme/scope switchers, modified
//! filter, inline key recorder, change preview, individual and reset-all
//! confirmation, and JSON import/export.

use super::{
    ConfirmSpec, SettingsWindow, a11y_button, catalog, cmd_button, confirm_buttons, muted_note,
    on_activate, search_field_box, segment_item, segmented_group, status_box, tr,
    types::SettingsCommand,
};
use crate::ui::kit::{self, ButtonVariant, ThemeTokens};
use gpui::{AnyElement, Context, KeyDownEvent, SharedString, Window, div, prelude::*, px};

pub(super) fn handle_recorder_key(
    view: &mut SettingsWindow,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> bool {
    let Some(target_id) = view.recording_shortcut.clone() else {
        return false;
    };
    // Never hijack typing or IME composition inside a focused text input.
    if view.focused_input(window, cx).is_some() {
        view.recording_shortcut = None;
        cx.notify();
        return false;
    }
    if event.is_held {
        window.prevent_default();
        cx.stop_propagation();
        return true;
    }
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
            scope: view.state.shortcuts.scope.clone(),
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

    if let Some(review) = &snap.review {
        let heading = tr(english, "预览快捷键更改", "Review shortcut changes");
        items.push(
            div()
                .w_full()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(8.))
                .mb(px(8.))
                .child(
                    div()
                        .flex_1()
                        .text_color(t.text)
                        .text_size(t.text_md)
                        .child(heading),
                )
                .child(cmd_button(
                    SharedString::from(format!("settings-keys-cancel-{}", review.id)),
                    tr(english, "取消", "Cancel"),
                    ButtonVariant::Secondary,
                    false,
                    SettingsCommand::ShortcutCancel(review.id),
                    t,
                    cx,
                ))
                .child(cmd_button(
                    SharedString::from(format!("settings-keys-apply-{}", review.id)),
                    tr(english, "应用更改", "Apply changes"),
                    ButtonVariant::Primary,
                    false,
                    SettingsCommand::ShortcutApply(review.id),
                    t,
                    cx,
                ))
                .into_any_element(),
        );
        items.push(status_box(
            "settings-key-review",
            review.text.clone(),
            12.,
            10.,
            8.,
            t,
        ));
        return items;
    }
    if let Some(status) = &snap.status {
        items.push(status_box(
            "settings-shortcuts-status",
            status.clone(),
            12.,
            10.,
            4.,
            t,
        ));
    }

    // Tools bar: search box + "只看改过的 N" + Import / Export / Reset all.
    let search_focused = view.shortcut_search.read(cx).focus.is_focused(window);
    let entity_mod = cx.entity().downgrade();
    let only_modified = view.shortcuts_only_modified;
    let modified_label = if english {
        format!("Modified only {}", snap.modified_count)
    } else {
        format!("只看改过的 {}", snap.modified_count)
    };

    let reset_all_el = confirm_buttons(
        view,
        ConfirmSpec {
            key: "shortcuts-reset-all".into(),
            ask_id: "settings-shortcuts-reset-all".into(),
            ask_label: tr(english, "恢复全部默认", "Reset all"),
            confirm_label: tr(english, "确认恢复", "Confirm"),
            ask_variant: ButtonVariant::Secondary,
            disabled: !snap.can_reset_all,
            gap: 6.,
            command: SettingsCommand::ShortcutResetAll,
        },
        t,
        english,
        cx,
    );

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
                search_field_box(
                    view.shortcut_search.clone(),
                    tr(english, "搜索名称或按键", "Search name or key"),
                    t.bg,
                    search_focused,
                    t,
                    cx,
                )
                .on_key_down(cx.listener(SettingsWindow::handle_search_key))
                .flex_1()
                .min_w(px(180.)),
            )
            .child(
                kit::Button::secondary("settings-shortcuts-modified", modified_label, t)
                    .h(t.control_h_md)
                    .toggled(only_modified)
                    .on_press(move |_, cx| {
                        let _ = entity_mod.update(cx, |this, cx| {
                            this.shortcuts_only_modified = !this.shortcuts_only_modified;
                            this.reconcile_ephemeral();
                            cx.notify();
                        });
                    }),
            )
            .child(cmd_button(
                "settings-shortcuts-import",
                tr(english, "导入", "Import"),
                ButtonVariant::Secondary,
                false,
                SettingsCommand::ShortcutImport,
                t,
                cx,
            ))
            .child(cmd_button(
                "settings-shortcuts-export",
                tr(english, "导出", "Export"),
                ButtonVariant::Secondary,
                false,
                SettingsCommand::ShortcutExport,
                t,
                cx,
            ))
            .child(reset_all_el)
            .into_any_element(),
    );

    // Scheme and content-scope selector rows.
    let seg_row = |bar_id: &'static str,
                   row_id: &str,
                   item_prefix: &'static str,
                   title: &str,
                   entries: &[(String, String, String)],
                   current: &str,
                   px_pad: f32,
                   make_cmd: fn(String) -> SettingsCommand| {
        let entity = cx.entity().downgrade();
        let control = segmented_group(
            bar_id,
            title.to_owned(),
            t,
            entries.iter().enumerate().map(|(i, (id, zh, en))| {
                let sid = id.clone();
                let e = entity.clone();
                segment_item(
                    SharedString::from(format!("{item_prefix}-{i}")),
                    tr(english, zh, en).to_owned(),
                    *id == current,
                    false,
                    None,
                    t,
                    move |window, cx| {
                        let _ = e.update(cx, |this, cx| {
                            this.emit(make_cmd(sid.clone()), window, cx);
                        });
                    },
                )
                .h(t.control_h_md)
                .px(px(px_pad))
            }),
        )
        .into_any_element();
        view.render_action_row(row_id, title, None, control, t)
    };
    if !snap.schemes.is_empty() {
        items.push(seg_row(
            "settings-shortcut-schemes",
            "settings-shortcuts-scheme-row",
            "settings-scheme",
            tr(english, "按键方案", "Keymap scheme"),
            &snap.schemes,
            &snap.scheme,
            11.,
            SettingsCommand::ShortcutScheme,
        ));
    }
    if !snap.scopes.is_empty() {
        items.push(seg_row(
            "settings-shortcut-scopes",
            "settings-shortcuts-scope-row",
            "settings-scope",
            tr(english, "适用范围", "Content scope"),
            &snap.scopes,
            &snap.scope,
            10.,
            SettingsCommand::ShortcutScope,
        ));
    }

    items.push(muted_note(
        if snap.persisted {
            tr(
                english,
                "按键方案与自定义绑定会自动保存到当前资料。",
                "Scheme and custom bindings are saved to your profile automatically.",
            )
        } else {
            tr(
                english,
                "当前为隐私或临时窗口，快捷键更改仅在本次窗口内生效。",
                "Privacy or temporary window: shortcut changes apply to this window only.",
            )
        },
        8.,
        t,
    ));

    // Filter rows by query and modified-only toggle without per-row heap allocations.
    let terms = catalog::QueryTerms::parse(&view.shortcut_query);
    let mut last_group: Option<&str> = None;
    let mut shown = 0usize;

    for row in &snap.rows {
        if only_modified && !row.customized {
            continue;
        }
        if !terms.is_empty() && !catalog::shortcut_row_matches_terms(row, &terms) {
            continue;
        }
        shown += 1;

        let group_label = if english {
            row.group_en.as_str()
        } else {
            row.group_zh.as_str()
        };
        if last_group != Some(group_label) {
            last_group = Some(group_label);
            items.push(view.render_section_heading(group_label, false, t));
        }

        let label = if english {
            row.label_en.clone()
        } else {
            row.label_zh.clone()
        };
        let is_rec = view.recording_shortcut.as_deref() == Some(row.id.as_str());
        let right = {
            let rec_scope = snap.scope.clone();
            let rec_id = row.id.clone();
            let e_rec = cx.entity().downgrade();
            let kbd_text = if is_rec {
                tr(english, "按下新按键", "Press new key").to_owned()
            } else if row.keys.is_empty() {
                tr(english, "未设置", "Unassigned").to_owned()
            } else {
                row.keys.join(" / ")
            };
            let key_btn = on_activate(
                a11y_button(
                    format!("settings-key-rec-{}-{}", snap.scope, row.id),
                    if english {
                        format!("Change shortcut for {label}")
                    } else {
                        format!("修改{label}的快捷键")
                    },
                    t,
                )
                .min_w(px(32.))
                .h(px(26.))
                .px(px(8.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(t.r_sm)
                .bg(t.bg)
                .border_1()
                .border_color(if is_rec { t.accent } else { gpui::rgba(0) })
                .font_family(t.font_mono)
                .text_size(t.text_sm)
                .text_color(if !is_rec && row.keys.is_empty() {
                    t.text_dim
                } else {
                    t.text
                })
                .hover(move |s| s.bg(t.hover)),
                move |window, cx| {
                    let _ = e_rec.update(cx, |this, cx| {
                        if this.state.shortcuts.scope != rec_scope
                            || !super::valid_recording_target(
                                &this.state,
                                &this.nav,
                                &this.shortcut_query,
                                this.shortcuts_only_modified,
                                &rec_id,
                            )
                        {
                            return;
                        }
                        let start = this.recording_shortcut.as_deref() != Some(rec_id.as_str());
                        this.recording_shortcut = start.then(|| rec_id.clone());
                        // Move focus off any text field so the next key reaches handle_recorder_key.
                        if start {
                            window.focus(&this.focus, cx);
                        }
                        cx.notify();
                    });
                },
            )
            .child(kbd_text);

            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(key_btn)
                .when(row.customized, |el| {
                    let accessible = if english {
                        format!("Reset shortcut for {label}")
                    } else {
                        format!("恢复{label}的快捷键")
                    };
                    el.child(
                        cmd_button(
                            SharedString::from(format!(
                                "settings-key-reset-{}-{}",
                                snap.scope, row.id
                            )),
                            tr(english, "恢复", "Reset"),
                            ButtonVariant::Ghost,
                            false,
                            SettingsCommand::ShortcutReset {
                                scope: snap.scope.clone(),
                                id: row.id.clone(),
                            },
                            t,
                            cx,
                        )
                        .aria_label(accessible),
                    )
                })
        };

        items.push(
            div()
                .w_full()
                .flex_none()
                .min_h(px(40.))
                .py(px(4.))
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
                        .child(div().text_size(t.text_md).text_color(t.text).child(label)),
                )
                .child(right)
                .into_any_element(),
        );
    }

    if shown == 0 {
        items.push(muted_note(
            tr(english, "没有符合的快捷键", "No matching shortcuts"),
            24.,
            t,
        ));
    }

    items
}
