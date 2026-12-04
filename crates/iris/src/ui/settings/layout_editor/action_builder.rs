//! Visual `ActionButton` builder for the declarative Layout Editor:
//! pick any core action or installed plugin command (`plugin:<pid>:<cid>`),
//! optional right-click `alt_action`, 47-icon live SVG grid via `Icon::ALL`,
//! custom label input, fold priority, and live preview.

use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use iris_api::LayoutItem;
use iris_app::LayoutZone;
use iris_core::keymap::{self, ActionCategory};
use iris_core::locale::UiLocale;

use super::super::super::WindowShell;
use super::super::super::kit::form::{chip_button, segmented};
use super::super::super::kit::text_field::{
    TextFieldKind, TextFieldSpec, TextInputState, render_text_field,
};
use super::super::super::kit::{
    badge_pill, hbetween, hstack, icon, section_label, surface_card, tip, vstack,
};
use super::super::super::state::{LayoutActionCategory, LayoutActionDraft};
use super::super::super::strings::settings::{self as s_str, layout as s_ws};
use super::super::super::views::model_listener;
use super::on_layout_edit;
use crate::assets::Icon;
use crate::theme::ThemeTokens;

const LABEL_FORM_KEY: &str = "settings:layout-action-label";

pub(super) fn action_display_title(m: &WindowShell, action: &str) -> String {
    if let Some(rest) = action.strip_prefix("plugin:")
        && let Some((pid, cid)) = rest.split_once(':')
    {
        return m
            .plugins()
            .commands()
            .into_iter()
            .find(|(p, _, cmd)| *p == pid && cmd.id == cid)
            .map(|(_, pname, cmd)| format!("{pname} · {}", cmd.title))
            .unwrap_or_else(|| format!("{pid}:{cid}"));
    }
    super::super::super::strings::actions::action_title(m.ui_locale(), action).to_string()
}

fn core_category_to_tab(cat: ActionCategory) -> LayoutActionCategory {
    match cat {
        ActionCategory::Playback => LayoutActionCategory::Playback,
        ActionCategory::AudioSub => LayoutActionCategory::AudioSub,
        ActionCategory::View => LayoutActionCategory::View,
        ActionCategory::Photo => LayoutActionCategory::Photo,
        ActionCategory::Files => LayoutActionCategory::Files,
        ActionCategory::Window => LayoutActionCategory::Window,
    }
}

fn tab_to_core_category(tab: LayoutActionCategory) -> Option<ActionCategory> {
    match tab {
        LayoutActionCategory::Playback => Some(ActionCategory::Playback),
        LayoutActionCategory::AudioSub => Some(ActionCategory::AudioSub),
        LayoutActionCategory::View => Some(ActionCategory::View),
        LayoutActionCategory::Photo => Some(ActionCategory::Photo),
        LayoutActionCategory::Files => Some(ActionCategory::Files),
        LayoutActionCategory::Window => Some(ActionCategory::Window),
        LayoutActionCategory::Plugins => None,
    }
}

fn reset_label_buffer(shell: &mut WindowShell, seed: &str) {
    if seed.is_empty() {
        shell.text_inputs.form_fields.remove(LABEL_FORM_KEY);
    } else {
        shell
            .text_inputs
            .form_fields
            .insert(LABEL_FORM_KEY.to_string(), TextInputState::with_text(seed));
    }
    if shell.text_inputs.active_form_key.as_deref() == Some(LABEL_FORM_KEY) {
        shell.text_inputs.active_form_key = None;
    }
}

pub(super) fn close_action_builder(shell: &mut WindowShell) {
    shell.overlays.layout_action_builder_open = false;
    reset_label_buffer(shell, "");
}

fn open_new_action_builder(shell: &mut WindowShell) {
    shell.overlays.layout_action_draft = LayoutActionDraft::default();
    reset_label_buffer(shell, "");
    shell.overlays.layout_action_builder_open = true;
}

pub(super) fn render_insert_toolbar(
    model: &Entity<WindowShell>,
    zone: LayoutZone,
    row_ix: usize,
    builder_open: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> impl IntoElement {
    let chip = |id: &'static str, lbl: &'static str, item: LayoutItem| {
        chip_button(id, lbl, false, t).on_click(on_layout_edit(model, move |wb, b| {
            wb.layout_insert_item(zone, row_ix, item.clone(), b)
        }))
    };
    hstack(6.)
        .flex_wrap()
        .child(
            chip_button("ins-action-btn", s_ws::ins_action_btn(loc), builder_open, t).on_click(
                model_listener(model, move |this, _, _, cx| {
                    if this.overlays.layout_action_builder_open {
                        close_action_builder(this);
                    } else {
                        open_new_action_builder(this);
                    }
                    this.notify_ui(cx);
                }),
            ),
        )
        .child(chip(
            "ins-spacer",
            s_ws::ins_spacer_btn(loc),
            LayoutItem::Spacer,
        ))
        .child(chip(
            "ins-sep",
            s_ws::ins_sep_btn(loc),
            LayoutItem::Separator,
        ))
        .when(zone != LayoutZone::Titlebar, |d| {
            d.child(chip(
                "ins-pl-status",
                s_ws::ins_pl_status_btn(loc),
                LayoutItem::PluginStatusSlot,
            ))
            .child(chip(
                "ins-pl-toolbar",
                s_ws::ins_pl_toolbar_btn(loc),
                LayoutItem::PluginToolbarSlot,
            ))
        })
}

pub(super) fn open_edit_action_builder(
    shell: &mut WindowShell,
    slot_ix: usize,
    action: &str,
    alt_action: Option<&str>,
    icon_name: Option<&str>,
    label: Option<&str>,
    priority: u8,
) {
    let category = if action.starts_with("plugin:") {
        LayoutActionCategory::Plugins
    } else {
        keymap::find_action(action)
            .map(|entry| core_category_to_tab(entry.category))
            .unwrap_or(LayoutActionCategory::Playback)
    };
    let seed = label.unwrap_or("").to_string();
    shell.overlays.layout_action_draft = LayoutActionDraft {
        editing_slot: Some(slot_ix),
        action: action.to_string(),
        alt_action: alt_action.map(str::to_string),
        icon: icon_name.map(str::to_string),
        label_seed: seed.clone(),
        priority: priority.min(3),
        picking_alt: false,
        category,
    };
    reset_label_buffer(shell, &seed);
    shell.overlays.layout_action_builder_open = true;
}

fn live_label_text(shell: &WindowShell) -> String {
    shell
        .text_inputs
        .form_fields
        .get(LABEL_FORM_KEY)
        .map(|s| s.text().to_string())
        .unwrap_or_else(|| shell.overlays.layout_action_draft.label_seed.clone())
}

pub(super) fn render_action_builder(
    model: &Entity<WindowShell>,
    zone: LayoutZone,
    row_ix: usize,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let draft = m.overlays.layout_action_draft.clone();
    let is_editing = draft.editing_slot.is_some();
    let cur_label = live_label_text(m);
    let left_title = action_display_title(m, &draft.action);
    let right_title = draft
        .alt_action
        .as_deref()
        .map(|a| action_display_title(m, a));
    let active_target = if draft.picking_alt {
        draft.alt_action.as_deref()
    } else {
        Some(draft.action.as_str())
    };
    let picking_alt = draft.picking_alt;

    let action_chips: Vec<AnyElement> = if let Some(core_cat) = tab_to_core_category(draft.category)
    {
        keymap::actions()
            .iter()
            .filter(|a| a.category == core_cat)
            .enumerate()
            .map(|(i, entry)| {
                let id_str = entry.id.to_string();
                let selected = active_target == Some(entry.id);
                let title = super::super::super::strings::actions::action_title(loc, entry.id);
                chip_button(("ab-core", i), title, selected, t)
                    .on_click(model_listener(model, move |this, _, _, cx| {
                        if picking_alt {
                            this.overlays.layout_action_draft.alt_action = Some(id_str.clone());
                        } else {
                            this.overlays.layout_action_draft.action = id_str.clone();
                        }
                        this.notify_ui(cx);
                    }))
                    .into_any_element()
            })
            .collect()
    } else {
        m.plugins()
            .commands()
            .into_iter()
            .enumerate()
            .map(|(i, (pid, pname, cmd))| {
                let target_ref = format!("plugin:{pid}:{}", cmd.id);
                let selected = active_target == Some(target_ref.as_str());
                let title = format!("{pname} · {}", cmd.title);
                chip_button(("ab-plugin", i), title, selected, t)
                    .on_click(model_listener(model, move |this, _, _, cx| {
                        if picking_alt {
                            this.overlays.layout_action_draft.alt_action = Some(target_ref.clone());
                        } else {
                            this.overlays.layout_action_draft.action = target_ref.clone();
                        }
                        this.notify_ui(cx);
                    }))
                    .into_any_element()
            })
            .collect()
    };

    let icon_cells = Icon::ALL.iter().enumerate().map(|(i, &glyph)| {
        let name = glyph.name();
        let selected = draft
            .icon
            .as_deref()
            .is_some_and(|cur| cur.eq_ignore_ascii_case(name));
        div()
            .id(("ab-icon", i))
            .size(px(28.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(t.radius_sm)
            .cursor_pointer()
            .border_1()
            .border_color(if selected { t.accent } else { t.line })
            .bg(if selected { t.selected } else { t.window_bg })
            .when(!selected, |d| {
                d.hover(|s| s.bg(t.hover).border_color(t.line_strong))
            })
            .tooltip(tip(name, None))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(model_listener(model, move |this, _, _, cx| {
                this.overlays.layout_action_draft.icon = Some(name.to_string());
                this.notify_ui(cx);
            }))
            .child(icon(
                glyph,
                14.,
                if selected { t.accent } else { t.text_dim },
            ))
    });

    let label_input = render_text_field(
        model,
        TextFieldSpec {
            id: SharedString::new_static("layout-action-label-input"),
            kind: TextFieldKind::Form {
                key: LABEL_FORM_KEY.to_string(),
                seed: Some(draft.label_seed.clone()),
                secret: false,
                on_enter: None,
            },
            placeholder: SharedString::new_static(s_ws::ab_label_placeholder(loc)),
            height: t.control_h_md,
            leading_icon: None,
            borderless: false,
        },
        None,
        cx,
    );

    let preview_icon = draft.icon.as_deref().and_then(Icon::from_name);
    let trimmed_label = cur_label.trim().to_string();
    let preview_text = if trimmed_label.is_empty() {
        left_title.clone()
    } else {
        trimmed_label.clone()
    };

    surface_card(10., t)
        .border_color(t.accent)
        .child(
            hbetween(8.)
                .child(
                    hstack(6.)
                        .child(
                            div()
                                .text_size(t.text_md)
                                .text_color(t.text)
                                .child(s_ws::ab_title(loc, is_editing)),
                        )
                        .child(badge_pill("ActionButton", true, t)),
                )
                .child(
                    chip_button("ab-close", s_str::cancel_label(loc), false, t).on_click(
                        model_listener(model, |this, _, _, cx| {
                            close_action_builder(this);
                            this.notify_ui(cx);
                        }),
                    ),
                ),
        )
        .child(
            hbetween(8.)
                .flex_wrap()
                .child(segmented(
                    "ab-target-mode",
                    &s_ws::ab_target_mode_options(loc),
                    draft.picking_alt,
                    t,
                    model,
                    |this, alt_mode, _, cx| {
                        this.overlays.layout_action_draft.picking_alt = alt_mode;
                        this.notify_ui(cx);
                    },
                ))
                .child(
                    hstack(6.)
                        .flex_wrap()
                        .child(
                            div()
                                .text_size(t.text_xs)
                                .text_color(t.text_dim)
                                .child(s_ws::ab_left_summary(loc, &left_title)),
                        )
                        .when_some(right_title.clone(), |d, rt| {
                            d.child(
                                div()
                                    .text_size(t.text_xs)
                                    .text_color(t.text_faint)
                                    .child(s_ws::ab_right_summary(loc, &rt)),
                            )
                            .child(
                                chip_button("ab-clear-alt", s_ws::ab_clear_alt_btn(loc), false, t)
                                    .on_click(model_listener(model, |this, _, _, cx| {
                                        this.overlays.layout_action_draft.alt_action = None;
                                        this.notify_ui(cx);
                                    })),
                            )
                        }),
                ),
        )
        .child(segmented(
            "ab-category",
            &s_ws::ab_category_options(loc),
            draft.category,
            t,
            model,
            |this, cat, _, cx| {
                this.overlays.layout_action_draft.category = cat;
                this.notify_ui(cx);
            },
        ))
        .child(if action_chips.is_empty() {
            div()
                .py(px(6.))
                .text_size(t.text_sm)
                .text_color(t.text_faint)
                .child(s_ws::ab_no_plugin_commands(loc))
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_wrap()
                .gap(px(5.))
                .children(action_chips)
                .into_any_element()
        })
        .child(
            vstack(6.)
                .child(
                    hbetween(8.)
                        .child(section_label(s_ws::ab_pick_icon_section(loc), t))
                        .child(
                            chip_button(
                                "ab-icon-none",
                                s_ws::ab_no_icon_btn(loc),
                                draft.icon.is_none(),
                                t,
                            )
                            .on_click(model_listener(
                                model,
                                |this, _, _, cx| {
                                    this.overlays.layout_action_draft.icon = None;
                                    this.notify_ui(cx);
                                },
                            )),
                        ),
                )
                .child(div().flex().flex_wrap().gap(px(4.)).children(icon_cells)),
        )
        .child(
            hbetween(8.)
                .flex_wrap()
                .child(
                    hstack(6.)
                        .flex_1()
                        .min_w(px(220.))
                        .child(
                            div()
                                .flex_none()
                                .text_size(t.text_sm)
                                .text_color(t.text_dim)
                                .child(s_ws::ab_custom_label(loc)),
                        )
                        .child(div().flex_1().min_w(px(140.)).child(label_input))
                        .when(!cur_label.is_empty(), |d| {
                            d.child(
                                chip_button(
                                    "ab-clear-lbl",
                                    s_ws::ab_clear_label_btn(loc),
                                    false,
                                    t,
                                )
                                .on_click(model_listener(
                                    model,
                                    |this, _, _, cx| {
                                        this.overlays.layout_action_draft.label_seed.clear();
                                        reset_label_buffer(this, "");
                                        this.notify_ui(cx);
                                    },
                                )),
                            )
                        }),
                )
                .child(
                    hstack(6.)
                        .flex_none()
                        .child(
                            div()
                                .text_size(t.text_sm)
                                .text_color(t.text_dim)
                                .child(s_ws::ab_priority_label(loc)),
                        )
                        .child(segmented(
                            "ab-priority",
                            &s_ws::priority_options(loc),
                            draft.priority.min(3),
                            t,
                            model,
                            |this, prio, _, cx| {
                                this.overlays.layout_action_draft.priority = prio;
                                this.notify_ui(cx);
                            },
                        )),
                ),
        )
        .child(
            hbetween(8.)
                .pt(px(6.))
                .border_t_1()
                .border_color(t.line)
                .child(
                    hstack(6.)
                        .child(
                            div()
                                .text_size(t.text_xs)
                                .text_color(t.text_faint)
                                .child(s_ws::ab_preview_label(loc)),
                        )
                        .child(
                            hstack(5.)
                                .h(t.control_h_sm)
                                .px(px(8.))
                                .rounded(t.radius_sm)
                                .bg(t.window_bg)
                                .border_1()
                                .border_color(t.line_strong)
                                .when_some(preview_icon, |d, g| d.child(icon(g, 14., t.text)))
                                .when(preview_icon.is_none() || !trimmed_label.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .text_size(t.text_sm)
                                            .text_color(t.text)
                                            .child(preview_text),
                                    )
                                }),
                        )
                        .when(right_title.is_some(), |d| {
                            d.child(badge_pill(s_ws::ab_has_alt_badge(loc), false, t))
                        }),
                )
                .child(
                    chip_button("ab-commit", s_ws::ab_commit_btn(loc, is_editing), true, t)
                        .on_click(model_listener(model, move |this, _, _, cx| {
                            let cur = this.ui_locale();
                            let d = this.overlays.layout_action_draft.clone();
                            let lbl = live_label_text(this).trim().to_string();
                            let item = LayoutItem::ActionButton {
                                action: d.action,
                                alt_action: d.alt_action,
                                icon: d.icon,
                                label: (!lbl.is_empty()).then_some(lbl),
                                priority: d.priority.min(3),
                            };
                            let base = this.effective_shell_layout();
                            let res = if let Some(slot_ix) = d.editing_slot {
                                this.app
                                    .workbench_mut()
                                    .layout_update_item(zone, row_ix, slot_ix, item, &base)
                                    .map(|wb| (slot_ix, wb, s_ws::ab_updated_toast(cur)))
                            } else {
                                this.app
                                    .workbench_mut()
                                    .layout_try_insert_item(zone, row_ix, item, &base)
                                    .map(|(new_ix, wb)| (new_ix, wb, s_ws::ab_added_toast(cur)))
                            };
                            match res {
                                Ok((slot_ix, wb, msg)) => {
                                    this.overlays.layout_editor_selected_slot = Some(slot_ix);
                                    close_action_builder(this);
                                    this.apply_workbench_changes(wb, None, cx);
                                    this.show_toast(msg, cx);
                                }
                                Err(err) => this.show_error_toast(err, cx),
                            }
                        })),
                ),
        )
        .into_any_element()
}
