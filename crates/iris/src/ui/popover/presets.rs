//! Top-right workspace & plugin presets dropdown popover (`PopoverKind::Presets`).
//!
//! Displays Built-in, Plugin-contributed, and Custom presets with active/modified
//! indicators, keyboard navigation (`Up`/`Down`/`Home`/`End`/`Enter`), and sticky
//! save/update/reapply/manage actions, deriving both rendered rows and keyboard
//! navigation entries from a single [`PopoverModel`].

use crate::ui::kit::IconSize;
use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement, Rgba,
    SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px, svg,
};
use iris_core::locale::UiLocale;
use iris_core::preset::{PresetOrigin, WorkspacePreset};

use super::{
    FixedAction, PopoverAction, PopoverModel, RenderAction, RenderScrollNode, ScrollNode,
    popover_header,
};
use crate::assets::{Icon, custom_icon_path};
use crate::theme::{SPACE_SM, SPACE_XS, ThemeFonts, ThemeTokens};
use crate::ui::WindowShell;
use crate::ui::kit::list_row::with_kb_focus_ring;
use crate::ui::kit::modal::menu_divider;
use crate::ui::kit::{badge_pill, ellipsis_text, hstack, icon};
use crate::ui::strings::presets as p_str;
use crate::ui::views::model_listener;

const SECTION_HEADER_PT: f32 = 5.;
const SECTION_HEADER_PB: f32 = 2.;
const PRESET_ROW_PAD_Y: f32 = 5.;
const PRESET_ROW_GAP_TIGHT: f32 = 1.;
const PLUGIN_BADGE_MAX_W: f32 = 96.;

fn preset_row_id(preset_id: &str) -> gpui::ElementId {
    use std::hash::{BuildHasher, RandomState};
    use std::sync::LazyLock;

    static HASHER: LazyLock<RandomState> = LazyLock::new(RandomState::new);
    gpui::ElementId::named_usize("preset-pop-row", HASHER.hash_one(preset_id) as usize)
}

pub(super) enum PresetsStatic {
    Header(&'static str),
    Divider,
}

pub(super) enum PresetsRow {
    Preset {
        preset: Box<WorkspacePreset>,
        active: bool,
        modified: bool,
        shortcut: Option<SharedString>,
    },
    FooterSaveNew,
    FooterUpdateActive {
        id: String,
    },
    FooterReapply,
    FooterManage,
}

pub(in crate::ui) fn render_preset_icon(
    origin: &PresetOrigin,
    size: IconSize,
    color: Rgba,
    t: ThemeTokens,
) -> AnyElement {
    match origin {
        PresetOrigin::Plugin {
            icon: Some(name), ..
        } => {
            if let Some(ic) = Icon::from_name(name) {
                icon(ic, size, color, t).into_any_element()
            } else if let Some(path) = custom_icon_path(name) {
                svg()
                    .path(path)
                    .size(size.pixels(t))
                    .flex_none()
                    .text_color(color)
                    .into_any_element()
            } else {
                icon(Icon::Puzzle, size, color, t).into_any_element()
            }
        }
        PresetOrigin::Plugin { icon: None, .. } => {
            icon(Icon::Puzzle, size, color, t).into_any_element()
        }
        PresetOrigin::Builtin | PresetOrigin::Custom => {
            icon(Icon::Layers, size, color, t).into_any_element()
        }
    }
}

fn build_presets_model_from_parts(
    loc: UiLocale,
    all: Vec<WorkspacePreset>,
    active_id: &str,
    modified: bool,
    mut shortcut_for: impl FnMut(&str) -> Option<SharedString>,
) -> PopoverModel<PresetsStatic, PresetsRow> {
    let mut builtin = Vec::new();
    let mut plugins = Vec::new();
    let mut custom = Vec::new();
    let mut active_custom_update: Option<(String, String)> = None;
    for preset in all {
        if modified && preset.id == active_id && preset.is_custom() {
            active_custom_update = Some((preset.id.clone(), preset.name.clone()));
        }
        match preset.origin {
            PresetOrigin::Builtin => builtin.push(preset),
            PresetOrigin::Plugin { .. } => plugins.push(preset),
            PresetOrigin::Custom => custom.push(preset),
        }
    }

    let mut scroll_nodes: Vec<ScrollNode<PresetsStatic, PresetsRow>> = Vec::new();
    let sections = [
        (p_str::section_builtin(loc), builtin),
        (p_str::section_plugins(loc), plugins),
        (p_str::section_custom(loc), custom),
    ];
    for (header, presets) in sections {
        if presets.is_empty() {
            continue;
        }
        if !scroll_nodes.is_empty() {
            scroll_nodes.push(ScrollNode::Static(PresetsStatic::Divider));
        }
        scroll_nodes.push(ScrollNode::Static(PresetsStatic::Header(header)));
        for preset in presets {
            let active = preset.id == active_id;
            let label: SharedString = p_str::preset_display_name(loc, &preset).into();
            let action = PopoverAction::ActivatePreset(preset.id.clone());
            let shortcut = shortcut_for(&preset.id);
            scroll_nodes.push(ScrollNode::Action {
                label,
                action,
                row: PresetsRow::Preset {
                    preset: Box::new(preset),
                    active,
                    modified,
                    shortcut,
                },
            });
        }
    }

    let mut trailing_fixed: Vec<FixedAction<PresetsRow>> = Vec::with_capacity(4);
    trailing_fixed.push(FixedAction {
        label: p_str::save_new_action(loc).into(),
        action: PopoverAction::SaveNewPreset,
        row: PresetsRow::FooterSaveNew,
    });
    if let Some((id, name)) = active_custom_update {
        trailing_fixed.push(FixedAction {
            label: p_str::update_active_action(loc, &name).into(),
            action: PopoverAction::UpdateActivePreset(id.clone()),
            row: PresetsRow::FooterUpdateActive { id },
        });
    }
    if modified {
        trailing_fixed.push(FixedAction {
            label: p_str::reapply_active_action(loc).into(),
            action: PopoverAction::ReapplyActivePreset,
            row: PresetsRow::FooterReapply,
        });
    }
    trailing_fixed.push(FixedAction {
        label: p_str::manage_presets_action(loc).into(),
        action: PopoverAction::ManagePresets,
        row: PresetsRow::FooterManage,
    });

    PopoverModel {
        leading_fixed: Vec::new(),
        scroll_nodes,
        trailing_fixed,
    }
}

pub(super) fn build_presets_model(m: &WindowShell) -> PopoverModel<PresetsStatic, PresetsRow> {
    let loc = m.ui_locale();
    let active_id = m.settings().active_preset.as_str();
    let modified = m.app.is_preset_modified();
    let all = m.app.all_presets();
    build_presets_model_from_parts(loc, all, active_id, modified, |id| {
        m.key_hint(&format!("preset:{id}"))
    })
}

fn section_header_row(label: &'static str, t: ThemeTokens) -> AnyElement {
    div()
        .w_full()
        .px(px(SPACE_SM))
        .pt(px(SECTION_HEADER_PT))
        .pb(px(SECTION_HEADER_PB))
        .text_size(t.text_xs)
        .text_color(t.text_faint)
        .child(label)
        .into_any_element()
}

fn footer_action_row(
    id: impl Into<SharedString>,
    label: SharedString,
    accent: bool,
    kb_focused: bool,
    t: ThemeTokens,
) -> gpui::Stateful<gpui::Div> {
    with_kb_focus_ring(
        div()
            .id(id.into())
            .w_full()
            .min_h(t.row_h)
            .px(px(SPACE_SM))
            .py(px(SPACE_XS))
            .rounded(t.radius_sm)
            .flex()
            .items_center()
            .cursor_pointer()
            .hover(move |s| s.bg(t.hover))
            .active(move |s| s.bg(t.selected))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                ellipsis_text(label)
                    .flex_1()
                    .text_size(t.text_sm)
                    .text_color(if accent { t.accent } else { t.text_muted }),
            ),
        kb_focused,
        t,
    )
}

struct PresetRowView<'a> {
    label: SharedString,
    preset: &'a WorkspacePreset,
    active: bool,
    modified: bool,
    shortcut: Option<SharedString>,
    kb_focused: bool,
}

fn render_preset_row(
    model: &Entity<WindowShell>,
    loc: UiLocale,
    row: PresetRowView<'_>,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let PresetRowView {
        label,
        preset,
        active,
        modified,
        shortcut,
        kb_focused,
    } = row;
    let mono_font = ThemeFonts::of(cx).mono;
    let desc = p_str::preset_display_description(loc, preset);
    let plugin_badge = match &preset.origin {
        PresetOrigin::Plugin { plugin_name, .. } if plugin_name.trim() != label.as_ref().trim() => {
            Some(plugin_name.clone())
        }
        _ => None,
    };
    let target_id = preset.id.clone();
    let icon_color = if active { t.accent } else { t.text_dim };

    with_kb_focus_ring(
        div()
            .id(preset_row_id(&target_id))
            .w_full()
            .px(px(SPACE_SM))
            .py(px(PRESET_ROW_PAD_Y))
            .rounded(t.radius_sm)
            .flex()
            .items_center()
            .gap(px(SPACE_SM))
            .cursor_pointer()
            .when(!active, |d| d.hover(move |s| s.bg(t.hover)))
            .active(move |s| s.bg(t.selected))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.dismiss_popover(cx);
                this.activate_preset(&target_id, Some(w), cx);
            }))
            .child(render_preset_icon(
                &preset.origin,
                IconSize::Sm,
                icon_color,
                t,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(PRESET_ROW_GAP_TIGHT))
                    .child(
                        hstack(5.)
                            .w_full()
                            .child(
                                ellipsis_text(label)
                                    .text_size(t.text_md)
                                    .text_color(if active { t.text } else { t.text_muted }),
                            )
                            .when_some(plugin_badge, |d, pname| {
                                d.child(
                                    badge_pill(pname, false, t, cx)
                                        .max_w(px(PLUGIN_BADGE_MAX_W))
                                        .overflow_hidden(),
                                )
                            })
                            .when(active && modified, |d| {
                                d.child(badge_pill(p_str::modified_badge(loc), true, t, cx))
                            }),
                    )
                    .when(!desc.trim().is_empty(), |d| {
                        d.child(
                            ellipsis_text(desc)
                                .w_full()
                                .text_size(t.text_xs)
                                .text_color(t.text_faint),
                        )
                    }),
            )
            .when_some(shortcut, |d, key| {
                d.child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .font_family(mono_font)
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(key),
                )
            })
            .when(active, |d| {
                d.child(icon(Icon::Check, IconSize::Sm, t.accent, t))
            }),
        kb_focused,
        t,
    )
    .when(active, |d| d.bg(t.selected))
    .into_any_element()
}

fn render_footer_row(
    model: &Entity<WindowShell>,
    item: RenderAction<PresetsRow>,
    t: ThemeTokens,
) -> AnyElement {
    let RenderAction {
        label,
        kb_focused,
        row,
        ..
    } = item;
    match row {
        PresetsRow::FooterSaveNew => {
            footer_action_row("preset-pop-save-new", label, true, kb_focused, t)
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.dismiss_popover(cx);
                    this.open_save_preset_dialog(w, cx);
                }))
                .into_any_element()
        }
        PresetsRow::FooterUpdateActive { id } => {
            footer_action_row("preset-pop-update-active", label, false, kb_focused, t)
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.dismiss_popover(cx);
                    this.update_preset_from_current(&id, Some(w), cx);
                }))
                .into_any_element()
        }
        PresetsRow::FooterReapply => {
            footer_action_row("preset-pop-reapply", label, false, kb_focused, t)
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.dismiss_popover(cx);
                    this.reapply_active_preset(Some(w), cx);
                }))
                .into_any_element()
        }
        PresetsRow::FooterManage => {
            footer_action_row("preset-pop-manage", label, false, kb_focused, t)
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.dismiss_popover(cx);
                    this.open_presets_settings(w, cx);
                }))
                .into_any_element()
        }
        PresetsRow::Preset { .. } => div().into_any_element(),
    }
}

pub(super) fn render_presets_popover(
    model: &Entity<WindowShell>,
    presets_model: PopoverModel<PresetsStatic, PresetsRow>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let cycle_hint = m.key_hint("cycle_preset");
    let parts = presets_model.into_render_parts(m.overlays.popover_index);

    let scroll_children: Vec<AnyElement> = parts
        .scroll
        .into_iter()
        .map(|node| match node {
            RenderScrollNode::Static(PresetsStatic::Header(label)) => section_header_row(label, t),
            RenderScrollNode::Static(PresetsStatic::Divider) => menu_divider(t).into_any_element(),
            RenderScrollNode::Action(RenderAction {
                label,
                kb_focused,
                row:
                    PresetsRow::Preset {
                        preset,
                        active,
                        modified,
                        shortcut,
                        ..
                    },
                ..
            }) => render_preset_row(
                model,
                loc,
                PresetRowView {
                    label,
                    preset: &preset,
                    active,
                    modified,
                    shortcut,
                    kb_focused,
                },
                t,
                cx,
            ),
            RenderScrollNode::Action(other) => render_footer_row(model, other, t),
        })
        .collect();

    let footer_rows: Vec<AnyElement> = parts
        .trailing
        .into_iter()
        .map(|item| render_footer_row(model, item, t))
        .collect();

    div()
        .w_full()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(popover_header(p_str::popover_title(loc), cycle_hint, t, cx))
        .child(
            div()
                .id("presets-popover-scroll")
                .w_full()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&m.overlays.menu_scroll)
                .p(px(SPACE_XS))
                .flex()
                .flex_col()
                .gap(px(PRESET_ROW_GAP_TIGHT))
                .children(scroll_children),
        )
        .child(
            div()
                .w_full()
                .flex_none()
                .p(px(SPACE_XS))
                .border_t_1()
                .border_color(t.line)
                .flex()
                .flex_col()
                .gap(px(PRESET_ROW_GAP_TIGHT))
                .children(footer_rows),
        )
}

#[cfg(test)]
mod tests {
    use iris_core::locale::UiLocale;
    use iris_core::preset::{PresetManager, PresetOrigin, WorkspacePreset};

    use super::{PresetsRow, PresetsStatic, build_presets_model_from_parts, preset_row_id};
    use crate::ui::popover::{PopoverAction, RenderScrollNode};

    #[test]
    fn presets_model_aligns_scroll_child_indices_sticky_footer_and_clamps_focus() {
        let mut all = PresetManager::builtin_presets();
        all.push(WorkspacePreset {
            id: "plugin:demo".into(),
            name: "Demo Focus".into(),
            description: String::new(),
            origin: PresetOrigin::Plugin {
                plugin_id: "demo".into(),
                plugin_name: "Demo".into(),
                icon: None,
            },
            layout: None,
            open_source: None,
            playback: None,
            plugins: None,
        });
        all.push(WorkspacePreset {
            id: "night-watch".into(),
            name: "Night Watch".into(),
            description: String::new(),
            origin: PresetOrigin::Custom,
            layout: None,
            open_source: None,
            playback: None,
            plugins: None,
        });

        let model =
            build_presets_model_from_parts(UiLocale::En, all, "night-watch", true, |_| None);
        let entries = model.entries();
        // 4 built-in + 1 plugin + 1 custom + 4 footer (SaveNew, UpdateActive, Reapply, Manage) = 10.
        assert_eq!(entries.len(), 10);
        // Built-in header at dom 0 -> rows at 1..=4.
        assert_eq!(entries[0].scroll_child, Some(1));
        assert_eq!(entries[3].scroll_child, Some(4));
        // Divider at 5, plugin header at 6 -> plugin preset at 7.
        assert_eq!(entries[4].scroll_child, Some(7));
        assert_eq!(
            entries[4].action,
            PopoverAction::ActivatePreset("plugin:demo".into())
        );
        // Divider at 8, custom header at 9 -> custom preset at 10.
        assert_eq!(entries[5].scroll_child, Some(10));
        assert_eq!(
            entries[5].action,
            PopoverAction::ActivatePreset("night-watch".into())
        );
        // Sticky footer actions have scroll_child == None.
        for footer in &entries[6..] {
            assert_eq!(footer.scroll_child, None);
        }
        assert_eq!(entries[6].action, PopoverAction::SaveNewPreset);
        assert_eq!(
            entries[7].action,
            PopoverAction::UpdateActivePreset("night-watch".into())
        );
        assert_eq!(entries[8].action, PopoverAction::ReapplyActivePreset);
        assert_eq!(entries[9].action, PopoverAction::ManagePresets);

        // Out-of-range focus index clamps cleanly to the last trailing footer action.
        let parts = model.into_render_parts(Some(999));
        let mut focused_scroll = 0usize;
        for node in &parts.scroll {
            match node {
                RenderScrollNode::Static(PresetsStatic::Header(_) | PresetsStatic::Divider) => {}
                RenderScrollNode::Action(a) => {
                    if a.kb_focused {
                        focused_scroll += 1;
                    }
                    assert!(matches!(a.row, PresetsRow::Preset { .. }));
                }
            }
        }
        assert_eq!(focused_scroll, 0);
        assert_eq!(parts.trailing.len(), 4);
        assert!(parts.trailing.last().unwrap().kb_focused);
    }

    #[test]
    fn preset_row_ids_follow_preset_identity_across_reordering() {
        assert_eq!(preset_row_id("night-watch"), preset_row_id("night-watch"));
        assert_ne!(preset_row_id("night-watch"), preset_row_id("plugin:demo"));
    }
}
