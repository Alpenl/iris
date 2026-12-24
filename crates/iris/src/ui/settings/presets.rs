//! Settings -> Appearance -> Presets sub-page:
//! active preset status card, built-in / plugin / custom preset management,
//! save/update/duplicate/edit/delete (2-click confirm) actions.

use crate::ui::kit::IconSize;
use gpui::{
    AnyElement, App, Entity, FontWeight, IntoElement, ParentElement, SharedString, Styled, div,
    prelude::FluentBuilder, px,
};
use iris_core::preset::{PresetOrigin, WorkspacePreset};

use super::super::WindowShell;
use super::super::kit::form::chip_button;
use super::super::kit::{
    Button, ButtonSize, ButtonVariant, badge_pill, hbetween, hstack, section_label, surface_card,
    vstack,
};
use super::super::popover::presets::render_preset_icon;
use super::super::strings::presets as p_str;
use super::super::strings::settings as s_str;
use super::super::views::model_listener;
use crate::theme::{SPACE_MD, SPACE_SM, SPACE_XS, ThemeTokens};

const PRESET_CARD_PAD: f32 = 10.;
const PRESET_TITLE_MIN_W: f32 = 180.;
const PRESET_META_GAP: f32 = 6.;
const PRESET_ICON_PT: f32 = 2.;

#[inline]
fn preset_action_element_id(kind: &str, preset_id: &str) -> SharedString {
    SharedString::from(format!("{kind}:{preset_id}"))
}

fn render_active_card(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    active_preset: Option<&WorkspacePreset>,
    modified: bool,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let loc = m.ui_locale();
    let active_name = active_preset
        .map(|p| p_str::preset_display_name(loc, p))
        .unwrap_or_else(|| p_str::default_preset_name(loc).to_owned());
    let is_custom = active_preset.is_some_and(WorkspacePreset::is_custom);
    let active_id = m.settings().active_preset.clone();
    let origin_badge = active_preset.and_then(|p| match &p.origin {
        PresetOrigin::Plugin { plugin_name, .. } if plugin_name.trim() == active_name.trim() => {
            None
        }
        origin => Some(p_str::preset_origin_badge(loc, origin)),
    });

    let mut actions = hstack(6.).flex_shrink_0().max_w_full().flex_wrap();
    if is_custom && modified {
        let upd_id = active_id.clone();
        actions = actions.child(
            chip_button("preset-active-update", p_str::update_btn(loc), false, t).on_click(
                model_listener(model, move |this, _, w, cx| {
                    this.update_preset_from_current(&upd_id, Some(w), cx);
                }),
            ),
        );
    }
    if modified {
        actions = actions.child(
            chip_button("preset-active-reapply", p_str::reapply_btn(loc), false, t).on_click(
                model_listener(model, |this, _, w, cx| {
                    this.reapply_active_preset(Some(w), cx);
                }),
            ),
        );
    }
    actions = actions.child(
        Button::text(
            "preset-save-current",
            p_str::save_current_btn(loc),
            ButtonVariant::Primary,
            ButtonSize::Sm,
            t,
        )
        .on_click(model_listener(model, |this, _, w, cx| {
            this.open_save_preset_dialog(w, cx);
        })),
    );

    surface_card(SPACE_SM, t)
        .p(px(SPACE_MD))
        .border_color(if modified { t.accent } else { t.line_strong })
        .child(
            hbetween(PRESET_CARD_PAD)
                .w_full()
                .flex_wrap()
                .gap_y(px(SPACE_SM))
                .child(
                    vstack(3.)
                        .flex_1()
                        .min_w(px(PRESET_TITLE_MIN_W))
                        .child(
                            div()
                                .text_size(t.text_xs)
                                .text_color(t.text_faint)
                                .child(p_str::active_card_label(loc)),
                        )
                        .child(
                            hstack(6.)
                                .w_full()
                                .flex_wrap()
                                .child(
                                    div()
                                        .text_size(t.text_lg)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.text)
                                        .child(active_name),
                                )
                                .when_some(origin_badge, |d, badge| {
                                    d.child(badge_pill(badge, false, t, cx))
                                })
                                .when(modified, |d| {
                                    d.child(badge_pill(p_str::modified_badge(loc), true, t, cx))
                                }),
                        ),
                )
                .child(actions),
        )
        .into_any_element()
}

fn render_preset_card(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    preset: &WorkspacePreset,
    modified: bool,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let loc = m.ui_locale();
    let active = preset.id == m.settings().active_preset;
    let name = p_str::preset_display_name(loc, preset);
    let desc = p_str::preset_display_description(loc, preset);
    let tags = p_str::preset_summary_tags(loc, preset);
    let origin_badge = match &preset.origin {
        PresetOrigin::Plugin { plugin_name, .. } if plugin_name.trim() != name.trim() => {
            Some(plugin_name.clone())
        }
        _ => None,
    };
    let is_custom = preset.is_custom();
    let id = preset.id.clone();
    let confirming_delete = is_custom && m.is_confirming_parts(&["delete-preset:", &id]);

    let mut actions = hstack(6.).flex_shrink_0().max_w_full().flex_wrap();
    if !active {
        let switch_id = id.clone();
        actions = actions.child(
            chip_button(
                preset_action_element_id("preset-switch", &switch_id),
                p_str::switch_btn(loc),
                false,
                t,
            )
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.activate_preset(&switch_id, Some(w), cx);
            })),
        );
    }
    if is_custom {
        let upd_id = id.clone();
        actions = actions.child(
            chip_button(
                preset_action_element_id("preset-update", &upd_id),
                p_str::update_btn(loc),
                false,
                t,
            )
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.update_preset_from_current(&upd_id, Some(w), cx);
            })),
        );
        let edit_id = id.clone();
        actions = actions.child(
            chip_button(
                preset_action_element_id("preset-edit", &edit_id),
                p_str::edit_btn(loc),
                false,
                t,
            )
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.open_edit_preset_dialog(&edit_id, w, cx);
            })),
        );
        let del_id = id.clone();
        let del_key = format!("delete-preset:{id}");
        actions = actions.child(
            Button::text(
                preset_action_element_id("preset-delete", &del_id),
                if confirming_delete {
                    s_str::confirm_again(loc)
                } else {
                    p_str::delete_btn(loc)
                },
                if confirming_delete {
                    ButtonVariant::Danger
                } else {
                    ButtonVariant::Secondary
                },
                ButtonSize::Sm,
                t,
            )
            .on_click(model_listener(model, move |this, _, w, cx| {
                if !this.confirm_destructive(del_key.clone(), cx) {
                    return;
                }
                this.delete_custom_preset(&del_id, Some(w), cx);
            })),
        );
    } else {
        let dup_id = id.clone();
        actions = actions.child(
            chip_button(
                preset_action_element_id("preset-dup", &dup_id),
                p_str::duplicate_btn(loc),
                false,
                t,
            )
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.duplicate_preset_as_custom(&dup_id, Some(w), cx);
            })),
        );
    }

    surface_card(PRESET_META_GAP, t)
        .p(px(PRESET_CARD_PAD))
        .when(active, |d| d.bg(t.selected).border_color(t.accent))
        .child(
            hbetween(PRESET_CARD_PAD)
                .w_full()
                .flex_wrap()
                .gap_y(px(PRESET_META_GAP))
                .child(
                    hstack(SPACE_SM)
                        .flex_1()
                        .min_w(px(PRESET_TITLE_MIN_W))
                        .items_start()
                        .child(div().pt(px(PRESET_ICON_PT)).child(render_preset_icon(
                            &preset.origin,
                            IconSize::Sm,
                            if active { t.accent } else { t.text_dim },
                            t,
                        )))
                        .child(
                            vstack(3.)
                                .flex_1()
                                .min_w_0()
                                .child(
                                    hstack(6.)
                                        .w_full()
                                        .flex_wrap()
                                        .child(
                                            div()
                                                .text_size(t.text_md)
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(t.text)
                                                .child(name),
                                        )
                                        .when(active, |d| {
                                            d.child(badge_pill(
                                                p_str::active_badge(loc),
                                                true,
                                                t,
                                                cx,
                                            ))
                                        })
                                        .when(active && modified, |d| {
                                            d.child(badge_pill(
                                                p_str::modified_badge(loc),
                                                true,
                                                t,
                                                cx,
                                            ))
                                        })
                                        .when_some(origin_badge, |d, pname| {
                                            d.child(badge_pill(pname, false, t, cx))
                                        }),
                                )
                                .when(!desc.trim().is_empty(), |d| {
                                    d.child(
                                        div()
                                            .text_size(t.text_xs)
                                            .text_color(t.text_dim)
                                            .child(desc),
                                    )
                                })
                                .when(!tags.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .gap(px(SPACE_XS))
                                            .pt(px(PRESET_ICON_PT))
                                            .children(
                                                tags.into_iter()
                                                    .map(|tag| badge_pill(tag, false, t, cx)),
                                            ),
                                    )
                                }),
                        ),
                )
                .child(actions),
        )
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
    let modified = m.app.is_preset_modified();
    let all = m.app.all_presets();
    let active_preset = all.iter().find(|p| p.id == active_id);

    let mut builtin = Vec::new();
    let mut plugins = Vec::new();
    let mut custom = Vec::new();
    for p in &all {
        match p.origin {
            PresetOrigin::Builtin => builtin.push(p),
            PresetOrigin::Plugin { .. } => plugins.push(p),
            PresetOrigin::Custom => custom.push(p),
        }
    }

    let build_cards = |list: Vec<&WorkspacePreset>| -> Vec<AnyElement> {
        list.into_iter()
            .map(|p| render_preset_card(model, m, p, modified, t, cx))
            .collect()
    };

    let custom_cards = build_cards(custom);
    let plugin_cards = build_cards(plugins);
    let builtin_cards = build_cards(builtin);

    vstack(14.)
        .w_full()
        .child(
            vstack(2.)
                .w_full()
                .child(
                    div()
                        .text_size(t.text_md)
                        .text_color(t.text)
                        .child(p_str::settings_heading(loc)),
                )
                .child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text_faint)
                        .child(p_str::settings_hint(loc)),
                ),
        )
        .child(render_active_card(model, m, active_preset, modified, t, cx))
        .child(
            vstack(6.)
                .w_full()
                .child(section_label(p_str::section_custom(loc), t))
                .when(custom_cards.is_empty(), |d| {
                    d.child(
                        surface_card(SPACE_XS, t).p(px(SPACE_MD)).child(
                            div()
                                .text_size(t.text_sm)
                                .text_color(t.text_faint)
                                .child(p_str::custom_empty_hint(loc)),
                        ),
                    )
                })
                .children(custom_cards),
        )
        .when(!plugin_cards.is_empty(), |d| {
            d.child(
                vstack(6.)
                    .w_full()
                    .child(section_label(p_str::section_plugins(loc), t))
                    .children(plugin_cards),
            )
        })
        .child(
            vstack(6.)
                .w_full()
                .child(section_label(p_str::section_builtin(loc), t))
                .children(builtin_cards),
        )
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
