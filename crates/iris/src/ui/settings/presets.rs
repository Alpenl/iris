//! One switchable row per preset. Additional actions stay with their owner.
use super::{MoreActions, confirm_button};
use crate::theme::ThemeTokens;
use crate::ui::{
    WindowShell,
    kit::{
        Button, ButtonSize, ButtonVariant, ellipsis_text, form::chip_button, hbetween, hstack,
        text_label, vstack,
    },
    strings::presets as p_str,
    views::model_listener,
};
use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, ParentElement, Role, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use iris_core::preset::WorkspacePreset;

fn preset_action_element_id(kind: &str, preset_id: &str) -> SharedString {
    SharedString::from(format!("{kind}:{preset_id}"))
}

fn preset_row(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    preset: &WorkspacePreset,
    modified: bool,
    t: ThemeTokens,
) -> AnyElement {
    let loc = m.ui_locale();
    let active = preset.id == m.settings().active_preset;
    let id = preset.id.clone();
    let name = p_str::preset_display_name(loc, preset);
    let mut desc = p_str::preset_display_description(loc, preset);
    if desc.is_empty() {
        desc = p_str::preset_summary_tags(loc, preset).join(loc.pick("、", ", "));
    }
    if let iris_core::preset::PresetOrigin::Plugin { plugin_name, .. } = &preset.origin
        && !plugin_name.trim().is_empty()
        && plugin_name.trim() != name.trim()
    {
        let source = p_str::from_plugin(loc, plugin_name);
        desc = if desc.is_empty() {
            source
        } else {
            format!("{source} · {desc}")
        };
    }
    let mut actions = hstack(6.).max_w_full().flex_wrap();
    let mut primary = hstack(6.).flex_wrap();
    if active && modified {
        let reapply = id.clone();
        primary = primary.child(
            chip_button(
                preset_action_element_id("preset-reapply", &id),
                p_str::reapply_btn(loc),
                false,
                t,
            )
            .on_click_in_row(model_listener(model, move |this, _, w, cx| {
                if this.settings().active_preset == reapply {
                    this.reapply_active_preset(Some(w), cx);
                }
            })),
        );
        if preset.is_custom() {
            let update = id.clone();
            primary = primary.child(
                chip_button(
                    preset_action_element_id("preset-update", &id),
                    p_str::update_btn(loc),
                    false,
                    t,
                )
                .on_click_in_row(model_listener(model, move |this, _, w, cx| {
                    if this.settings().active_preset == update {
                        this.update_preset_from_current(&update, Some(w), cx);
                    }
                })),
            );
        }
    }
    if preset.is_custom() {
        let confirming_delete = m.is_confirming_parts(&["delete-preset:", &id]);
        let edit_id = id.clone();
        actions = actions.child(
            chip_button(
                preset_action_element_id("preset-edit", &edit_id),
                p_str::edit_btn(loc),
                false,
                t,
            )
            .on_click_in_row(model_listener(model, move |this, _, w, cx| {
                this.open_edit_preset_dialog(&edit_id, w, cx);
            })),
        );
        let del_id = id.clone();
        let del_key = format!("delete-preset:{id}");
        actions = actions.child(
            confirm_button(
                preset_action_element_id("preset-delete", &del_id),
                p_str::delete_btn(loc),
                confirming_delete,
                ButtonSize::Sm,
                loc,
                t,
            )
            .on_click_in_row(model_listener(model, move |this, _, w, cx| {
                if !this.confirm_destructive(del_key.clone(), cx) {
                    return;
                }
                this.delete_custom_preset(&del_id, Some(w), cx);
            })),
        );
    }
    {
        let dup_id = id.clone();
        actions = actions.child(
            chip_button(
                preset_action_element_id("preset-dup", &dup_id),
                p_str::duplicate_btn(loc),
                false,
                t,
            )
            .on_click_in_row(model_listener(model, move |this, _, w, cx| {
                this.duplicate_preset_as_custom(&dup_id, Some(w), cx);
            })),
        );
    }

    let switch_id = id.clone();
    hbetween(8.)
        .id(preset_action_element_id("preset-switch", &id))
        .w_full()
        .py(px(9.))
        .px(px(6.))
        .border_b_1()
        .border_color(t.line)
        .flex_wrap()
        .role(Role::Button)
        .aria_label(format!(
            "{} · {}",
            if active {
                p_str::active_card_label(loc)
            } else {
                p_str::switch_btn(loc)
            },
            name
        ))
        .when(active, |d| d.bg(t.selected))
        .when(!active, |d| {
            d.cursor_pointer()
                .hover(|s| s.bg(t.hover))
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.activate_preset(&switch_id, Some(w), cx);
                }))
        })
        .child(text_label(if active { "✓" } else { "" }, t.text_md, t.accent).w(px(18.)))
        .child(
            vstack(3.)
                .min_w(px(110.))
                .flex_1()
                .child(
                    hstack(8.)
                        .child(ellipsis_text(name).text_size(t.text_md).text_color(t.text))
                        .when(active && modified, |d| {
                            d.child(text_label(p_str::modified_badge(loc), t.text_sm, t.accent))
                        }),
                )
                .when(!desc.is_empty(), |d| {
                    d.child(
                        ellipsis_text(desc)
                            .text_size(t.text_sm)
                            .text_color(t.text_muted),
                    )
                }),
        )
        .when(active && modified, |d| d.child(primary))
        .child(MoreActions {
            id: preset_action_element_id("preset-more", &id),
            loc,
            t,
            actions: actions.into_any_element(),
        })
        .into_any_element()
}

pub(super) fn render_presets_page(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let active_id = m.settings().active_preset.as_str();
    let modified = m.app.workbench().is_preset_modified();
    let mut all = m.app.all_presets();
    all.sort_by_key(|p| p.id != active_id);
    vstack(4.)
        .w_full()
        .child(
            div().flex().justify_end().child(
                Button::text(
                    "preset-save-current",
                    p_str::save_current_btn(loc),
                    ButtonVariant::Primary,
                    ButtonSize::Sm,
                    t,
                )
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.open_save_preset_dialog(w, cx)
                })),
            ),
        )
        .children(all.iter().map(|p| preset_row(model, m, p, modified, t)))
        .into_any_element()
}
#[cfg(test)]
mod tests {
    use super::preset_action_element_id;

    #[test]
    fn preset_action_ids_follow_preset_identity_instead_of_card_position() {
        let first = preset_action_element_id("preset-edit", "custom.first");
        let second = preset_action_element_id("preset-edit", "custom.second");
        assert_ne!(first, second);
        assert_eq!(first.as_ref(), "preset-edit:custom.first");
    }
}
