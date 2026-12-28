//! Workspace presets: pick one, then keep or drop what was changed since.

use gpui::{
    AnyElement, IntoElement, ParentElement, Rgba, SharedString, Styled, div,
    prelude::FluentBuilder, px, svg,
};
use iris_core::locale::UiLocale;
use iris_core::preset::{PresetOrigin, WorkspacePreset};

use super::menu::{PAD_X, row_shell};
use super::{MenuNode, PopoverAction};
use crate::assets::{Icon, custom_icon_path};
use crate::theme::{ThemeFonts, ThemeTokens};
use crate::ui::WindowShell;
use crate::ui::kit::{IconSize, ellipsis_text, icon, vstack};
use crate::ui::strings::presets as p_str;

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

pub(super) fn preset_nodes(m: &WindowShell) -> Vec<MenuNode> {
    nodes_from(
        m.ui_locale(),
        m.app.all_presets(),
        &m.settings().active_preset,
        m.app.workbench().is_preset_modified(),
        |id| m.key_hint(&format!("preset:{id}")),
    )
}

fn nodes_from(
    loc: UiLocale,
    presets: Vec<WorkspacePreset>,
    active_id: &str,
    modified: bool,
    shortcut_for: impl Fn(&str) -> Option<SharedString>,
) -> Vec<MenuNode> {
    let mut nodes = vec![MenuNode::note(p_str::popover_note(loc))];
    // Only your own presets can take changes; built-in and plugin ones stay as shipped.
    let update = presets
        .iter()
        .find(|preset| modified && preset.id == active_id && preset.is_custom())
        .map(|preset| (preset.id.clone(), preset.name.clone()));
    nodes.extend(presets.iter().map(|preset| {
        let active = preset.id == active_id;
        preset_node(
            loc,
            preset,
            active,
            active && modified,
            shortcut_for(&preset.id),
        )
    }));
    nodes.push(MenuNode::divider());
    if let Some((id, name)) = update {
        nodes.push(MenuNode::action(
            "preset-update",
            Icon::Check,
            p_str::update_active_action(loc, &name),
            None,
            PopoverAction::UpdateActivePreset(id),
        ));
    }
    if modified {
        nodes.push(MenuNode::action(
            "preset-reapply",
            Icon::Refresh,
            p_str::reapply_active_action(loc),
            None,
            PopoverAction::ReapplyActivePreset,
        ));
    }
    nodes.push(MenuNode::action(
        "preset-save-new",
        Icon::Plus,
        p_str::save_new_action(loc),
        None,
        PopoverAction::SaveNewPreset,
    ));
    nodes.push(MenuNode::action(
        "preset-manage",
        Icon::Settings,
        p_str::manage_presets_action(loc),
        None,
        PopoverAction::ManagePresets,
    ));
    nodes
}

fn preset_node(
    loc: UiLocale,
    preset: &WorkspacePreset,
    active: bool,
    modified: bool,
    shortcut: Option<SharedString>,
) -> MenuNode {
    let id = SharedString::from(format!("preset:{}", preset.id));
    let description: SharedString = match &preset.origin {
        PresetOrigin::Plugin { plugin_name, .. } => p_str::from_plugin(loc, plugin_name),
        _ => p_str::preset_display_description(loc, preset),
    }
    .into();
    MenuNode::custom(
        p_str::preset_display_name(loc, preset),
        PopoverAction::ActivatePreset(preset.id.clone()),
        move |state, model, t, cx| {
            row_shell(id.clone(), 36., 0., &state, model, t)
                .px(px(PAD_X))
                .py(px(7.))
                .when(active, |row| row.bg(t.selected))
                .child(
                    vstack(2.)
                        .flex_1()
                        .min_w_0()
                        .child(
                            ellipsis_text(state.label.clone())
                                .text_size(t.text_md)
                                .text_color(t.text),
                        )
                        .when(!description.is_empty(), |column| {
                            column.child(
                                ellipsis_text(description.clone())
                                    .text_size(t.text_xs)
                                    .text_color(t.text_dim),
                            )
                        }),
                )
                .when(modified, |row| {
                    row.child(
                        div()
                            .flex_none()
                            .text_size(t.text_xs)
                            .text_color(t.accent)
                            .child(p_str::modified_badge(loc)),
                    )
                })
                .when_some(shortcut.clone(), |row, keys| {
                    row.child(
                        div()
                            .flex_none()
                            .font_family(ThemeFonts::of(cx).mono)
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .child(keys),
                    )
                })
                .into_any_element()
        },
    )
}

#[cfg(test)]
mod tests {
    use iris_core::locale::UiLocale;
    use iris_core::preset::{PresetOrigin, PresetsStore, WorkspacePreset};

    use super::nodes_from;
    use crate::ui::popover::{PopoverAction, PopoverModel};

    fn presets() -> Vec<WorkspacePreset> {
        let mut all = PresetsStore::builtin_presets();
        for (id, origin) in [
            (
                "plugin:demo",
                PresetOrigin::Plugin {
                    plugin_id: "demo".into(),
                    plugin_name: "Demo".into(),
                    icon: None,
                },
            ),
            ("night-watch", PresetOrigin::Custom),
        ] {
            all.push(WorkspacePreset {
                id: id.into(),
                name: "Same name".into(),
                description: String::new(),
                origin,
                layout: None,
                open_source: None,
                playback: None,
                plugins: None,
            });
        }
        all
    }

    fn actions(active: &str, modified: bool) -> Vec<PopoverAction> {
        let model = PopoverModel(nodes_from(
            UiLocale::En,
            presets(),
            active,
            modified,
            |_| None,
        ));
        (0..model.entry_count())
            .map(|ix| model.entry_at(ix).unwrap().action)
            .collect()
    }

    #[test]
    fn keeping_and_dropping_changes_appear_only_when_there_are_any() {
        let count = presets().len();
        let clean = actions("night-watch", false);
        assert_eq!(clean.len(), count + 2);
        assert_eq!(
            clean[count..],
            [PopoverAction::SaveNewPreset, PopoverAction::ManagePresets]
        );
        let own = actions("night-watch", true);
        assert_eq!(
            own[count..],
            [
                PopoverAction::UpdateActivePreset("night-watch".into()),
                PopoverAction::ReapplyActivePreset,
                PopoverAction::SaveNewPreset,
                PopoverAction::ManagePresets,
            ]
        );
        // A plugin's preset can be put back, but not overwritten.
        let plugin = actions("plugin:demo", true);
        assert_eq!(plugin[count], PopoverAction::ReapplyActivePreset);
        assert_eq!(plugin.len(), count + 3);
    }

    #[test]
    fn same_named_presets_stay_separate() {
        let rows = actions("default", false);
        let first = PresetsStore::builtin_presets().len();
        assert_eq!(
            rows[first],
            PopoverAction::ActivatePreset("plugin:demo".into())
        );
        assert_eq!(
            rows[first + 1],
            PopoverAction::ActivatePreset("night-watch".into())
        );
    }
}
