//! Speed, photo zoom, after-playback, stream quality and plugin panels.

use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_app::UiLocale;
use iris_core::settings::OnEof;
use iris_core::settings::{MAX_SPEED, MIN_SPEED};

use super::actions::PluginControlId;
use super::menu::{GridCell, MenuRow, RowState, RowTail, row_shell, scaled};
use super::{MenuNode, PopoverAction};
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};
use crate::ui::WindowShell;
use crate::ui::controls::{playback_mode_icon, speed_label};
use crate::ui::kit::form::StepAvailability;
use crate::ui::kit::{IconSize, ellipsis_text, icon, tip};
use crate::ui::plugin_ui::overlay::resolve_overlay_color;
use crate::ui::plugin_ui::plugin_icon_svg;
use crate::ui::state::PopoverKind;
use crate::ui::strings::settings::media::on_eof_label;
use crate::ui::views::model_listener;

/// The speeds people actually pick; the buttons above reach every step in between.
const COMMON_SPEEDS: [f64; 7] = [0.5, 0.75, 1., 1.25, 1.5, 2., 3.];
const PHOTO_ZOOM_STEPS: [f64; 6] = [0.25, 0.5, 1., 2., 4., 8.];

pub(super) fn back_row(loc: UiLocale, kind: PopoverKind) -> MenuNode {
    let title = match kind {
        PopoverKind::Subtitles => loc.pick("字幕", "Subtitles"),
        PopoverKind::Audio => loc.pick("音轨", "Audio Track"),
        PopoverKind::Speed => loc.pick("倍速", "Speed"),
        PopoverKind::PhotoZoom => loc.pick("缩放", "Zoom"),
        PopoverKind::PluginOverflow => loc.pick("插件", "Plugins"),
        PopoverKind::Variants => loc.pick("清晰度", "Quality"),
        PopoverKind::PlaybackMode => loc.pick("播完后", "When Finished"),
        PopoverKind::Presets => loc.pick("工作区预设", "Workspace Presets"),
        PopoverKind::More => loc.pick("更多", "More"),
    };
    MenuNode::row(
        MenuRow {
            id: "popover-back".into(),
            icon: None,
            indent: 0.,
            tail: RowTail::Back,
        },
        title,
        PopoverAction::OpenPopover(PopoverKind::More),
    )
}

pub(super) fn speed_nodes(m: &WindowShell) -> Vec<MenuNode> {
    let current = m.playback_view().state().speed;
    let loc = m.ui_locale();
    let cells = COMMON_SPEEDS
        .iter()
        .map(|&speed| GridCell {
            label: format!("{speed}").into(),
            action: PopoverAction::SetSpeed(speed),
            selected: (current - speed).abs() < 1e-6,
        })
        .collect();
    vec![
        MenuNode::block(move |model, t, cx| {
            let steps = StepAvailability::between(current, MIN_SPEED, MAX_SPEED);
            let nudge = |id: &'static str, increment: bool| {
                div()
                    .w(scaled(44., t))
                    .h(scaled(36., t))
                    .flex_none()
                    .border_1()
                    .border_color(t.line_strong)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(steps.button(
                        id,
                        increment,
                        t,
                        model_listener(model, move |this: &mut WindowShell, _, _, cx| {
                            let (out, wb) = this.app.step_speed(if increment { 1 } else { -1 });
                            this.apply_remembered_playback_action(out, wb, cx);
                            this.notify_ui(cx);
                        }),
                    ))
                    .id((id, 1usize))
                    .tooltip(tip(
                        if increment {
                            loc.pick("快一点", "Faster")
                        } else {
                            loc.pick("慢一点", "Slower")
                        },
                        None,
                    ))
            };
            div()
                .w_full()
                .flex_none()
                .px(px(super::menu::PAD_X))
                .py(px(8.))
                .flex()
                .items_center()
                .justify_between()
                .child(nudge("speed-slower", false))
                .child(
                    div()
                        .font_family(ThemeFonts::of(cx).mono)
                        .text_size(scaled(22., t))
                        .text_color(t.text)
                        .child(speed_label(current)),
                )
                .child(nudge("speed-faster", true))
                .into_any_element()
        }),
        MenuNode::Grid("speed-opt", cells),
    ]
}

pub(super) fn photo_zoom_nodes(m: &WindowShell) -> Vec<MenuNode> {
    let loc = m.ui_locale();
    let fit = m.photo_fits_window();
    let width = m.active().image.fits_width();
    let current = m.photo_pixel_scale(m.photo_backing_scale());
    let actual = !fit && !width && current.is_some_and(|scale| (scale - 1.).abs() < 1e-9);
    let mut nodes = vec![MenuNode::choice(
        "zoom-fit",
        loc.pick("适应窗口", "Fit to Window"),
        m.key_hint("fit_image"),
        fit,
        0.,
        PopoverAction::dismiss("fit_image"),
    )];
    if m.photo_view_at_width().is_some() {
        nodes.push(MenuNode::choice(
            "zoom-width",
            loc.pick("适应宽度", "Fit to Width"),
            None,
            width,
            0.,
            PopoverAction::FitPhotoWidth,
        ));
    }
    if m.photo_view_at_scale(1.).is_some() {
        nodes.push(MenuNode::choice(
            "zoom-actual",
            loc.pick("原始大小", "Actual Size"),
            m.key_hint("toggle_image_size"),
            actual,
            0.,
            PopoverAction::SetPhotoScale(1.),
        ));
    }
    if let Some(scale) = current {
        nodes.push(MenuNode::stepper(
            "zoom-step",
            loc.pick("缩放", "Zoom"),
            format!("{:.0}%", scale * 100.),
            (
                scale,
                m.photo_zoom_step(scale, -1).map_or(scale, |_| f64::MIN),
                m.photo_zoom_step(scale, 1).map_or(scale, |_| f64::MAX),
            ),
            false,
            loc,
            move |this, direction, cx| {
                if let Some(next) = this.photo_zoom_step(scale, direction)
                    && let Some(view) = this.photo_view_at_scale(next)
                {
                    this.apply_photo_view(view, cx);
                }
            },
            |_, _| {},
        ));
    }
    if m.photo_filmstrip_available() {
        nodes.push(MenuNode::divider());
        nodes.push(MenuNode::switch(
            "zoom-keep",
            loc.pick("换照片时保持缩放", "Keep Zoom Between Photos"),
            None,
            m.photos.keep_view,
            PopoverAction::stay("photo_keep_view"),
        ));
        if m.photos.comparing() || m.can_compare_photos() {
            nodes.push(MenuNode::action(
                "zoom-compare",
                Icon::Photo,
                if m.photos.comparing() {
                    loc.pick("结束并排比较", "Stop Comparing")
                } else {
                    loc.pick("并排比较", "Compare Side by Side")
                },
                m.key_hint("photo_compare"),
                PopoverAction::dismiss("photo_compare"),
            ));
        }
        if m.can_open_gallery() {
            nodes.push(MenuNode::action(
                "zoom-gallery",
                Icon::Filmstrip,
                loc.pick("照片图库", "Photo Gallery"),
                m.key_hint("photo_gallery"),
                PopoverAction::dismiss("photo_gallery"),
            ));
        }
    }
    nodes
}

impl WindowShell {
    /// The next listed zoom in `direction` that this photo can actually be shown at.
    fn photo_zoom_step(&self, scale: f64, direction: isize) -> Option<f64> {
        let usable = |step: &f64| self.photo_view_at_scale(*step).is_some();
        if direction > 0 {
            PHOTO_ZOOM_STEPS
                .into_iter()
                .filter(|step| *step > scale + 1e-6)
                .find(usable)
        } else {
            PHOTO_ZOOM_STEPS
                .into_iter()
                .rev()
                .filter(|step| *step < scale - 1e-6)
                .find(usable)
        }
    }

    pub(super) fn apply_photo_view(
        &mut self,
        view: iris_core::geometry::ImageView,
        cx: &mut Context<Self>,
    ) {
        let previous = self.active().image;
        self.active_mut().image = view;
        self.apply_image_change(previous, cx);
    }

    pub(in crate::ui) fn stream_variant_control_label(&self) -> Option<String> {
        let meta = self.app.switchable_stream()?;
        Some(meta.reported_variant_index().map_or_else(
            || self.ui_locale().pick("未知", "Unknown").to_owned(),
            |i| split_quality(&meta.variants[i].label).0.to_owned(),
        ))
    }
}

pub(super) fn playback_mode_nodes(m: &WindowShell) -> Vec<MenuNode> {
    let loc = m.ui_locale();
    let current = m.app.effective_playback_mode();
    let title = loc.pick("播完后", "When Finished");
    let heading = MenuNode::block(move |_, t, _| {
        div()
            .w_full()
            .flex_none()
            .px(px(super::menu::PAD_X))
            .py(px(4.))
            .text_size(t.text_xs)
            .text_color(t.text_faint)
            .child(title)
            .into_any_element()
    });
    std::iter::once(heading)
        .chain(OnEof::ALL.into_iter().map(|mode| {
            MenuNode::custom(
                on_eof_label(loc, mode),
                PopoverAction::SetPlaybackMode(mode),
                move |state, model, t, _| {
                    let selected = current == mode;
                    row_shell(
                        format!("after-playback:{mode:?}").into(),
                        32.,
                        0.,
                        &state,
                        model,
                        t,
                    )
                    .text_color(if selected { t.text } else { t.text_muted })
                    .child(icon(playback_mode_icon(mode), IconSize::Sm, t.text_dim, t))
                    .child(ellipsis_text(state.label.clone()).flex_1())
                    .when(selected, |d| {
                        d.child(icon(Icon::Check, IconSize::Sm, t.accent, t))
                    })
                    .into_any_element()
                },
            )
        }))
        .collect()
}

/// Sources name a stream like `1080P · HEVC`: what you pick first, how it is encoded after.
fn split_quality(label: &str) -> (&str, Option<&str>) {
    match label.split_once(" · ") {
        Some((name, codec)) => (name, Some(codec)),
        None => (label, None),
    }
}

pub(super) fn quality_nodes(m: &WindowShell, indent: f32) -> Vec<MenuNode> {
    let Some(meta) = m.app.switchable_stream() else {
        return Vec::new();
    };
    let current = meta.reported_variant_index();
    meta.variants
        .iter()
        .enumerate()
        .map(|(ix, variant)| {
            let (name, codec) = split_quality(&variant.label);
            MenuNode::choice(
                format!("quality:{}", variant.id),
                name.to_owned(),
                codec.map(|codec| codec.to_owned().into()),
                current == Some(ix),
                indent,
                PopoverAction::SelectVariant(variant.id.clone()),
            )
        })
        .collect()
}

/// Buttons that found no place on the control bar.
fn waiting_buttons<T>(items: Vec<T>, inline: usize) -> Vec<T> {
    items.into_iter().skip(inline).collect()
}

/// Buttons without room on the control bar, then everything plugins currently report.
pub(super) fn plugin_nodes(m: &WindowShell, window: &Window) -> Vec<MenuNode> {
    let inline = m
        .current_dock_visibility(window)
        .map_or(0, |v| v.toolbar_inline);
    let buttons = waiting_buttons(m.visible_toolbar_buttons(), inline);
    let badges = m.visible_status_badges();
    let split = !buttons.is_empty() && !badges.is_empty();
    let mut nodes: Vec<MenuNode> = buttons
        .into_iter()
        .map(|(id, button)| button_node(id, button.clone()))
        .collect();
    if split {
        nodes.push(MenuNode::divider());
    }
    nodes.extend(
        badges
            .into_iter()
            .map(|(id, badge)| status_node(id, m.app.plugins().display_name(id), badge.clone())),
    );
    nodes
}

fn button_node(plugin_id: &str, button: iris_api::ToolbarButton) -> MenuNode {
    let action = PopoverAction::plugin_toolbar(plugin_id, &button);
    let pid = plugin_id.to_owned();
    MenuNode::custom(button.label.clone(), action, move |state, model, t, cx| {
        let color = button
            .color
            .as_ref()
            .map(|c| resolve_overlay_color(c, 1.0, t))
            .or((button.active || button.accent).then_some(t.accent));
        let path = button
            .icon
            .as_deref()
            .and_then(crate::assets::custom_icon_path)
            .unwrap_or_else(|| crate::assets::icon_path(Icon::Puzzle));
        let id = SharedString::from(format!("plugin-tb-ov:{pid}:{}", button.id));
        let row = row_shell(id, 32., 0., &state, model, t)
            .text_color(color.unwrap_or(t.text))
            .when_some(
                button.tooltip.clone().filter(|tooltip| !tooltip.is_empty()),
                |d, tooltip| d.tooltip(tip(tooltip, None)),
            )
            .child(plugin_icon_svg(
                path,
                t.icon_sm,
                color.unwrap_or(t.text_dim),
            ))
            .child(ellipsis_text(state.label.clone()).flex_1());
        probed(
            row,
            model,
            &pid,
            &button.id,
            Some(&button.action_id),
            false,
            cx,
        )
    })
}

fn status_node(plugin_id: &str, name: String, badge: iris_api::StatusBadge) -> MenuNode {
    let pid = plugin_id.to_owned();
    let shown = badge.clone();
    let content = move |row: gpui::Stateful<gpui::Div>, t: ThemeTokens| {
        let color = shown
            .color
            .as_ref()
            .map(|c| resolve_overlay_color(c, 1.0, t))
            .unwrap_or(if shown.accent { t.text } else { t.text_muted });
        row.text_color(t.text)
            .when_some(
                shown.tooltip.clone().filter(|tooltip| !tooltip.is_empty()),
                |d, tooltip| d.tooltip(tip(tooltip, None)),
            )
            .child(icon(Icon::Puzzle, IconSize::Sm, t.text_dim, t))
            .child(ellipsis_text(name.clone()).flex_1())
            .child(
                ellipsis_text(shown.text.clone())
                    .flex_none()
                    .max_w(gpui::relative(0.55))
                    .text_size(t.text_sm)
                    .text_color(color),
            )
    };
    let id = SharedString::from(format!("plugin-st-ov:{pid}:{}", badge.id));
    let Some(action_id) = badge.action_id.clone() else {
        return MenuNode::block(move |_, t, _| {
            let row = div()
                .id(id.clone())
                .w_full()
                .flex_none()
                .min_h(scaled(32., t))
                .px(px(super::menu::PAD_X))
                .flex()
                .items_center()
                .gap(px(10.))
                .text_size(t.text_md);
            content(row, t).into_any_element()
        });
    };
    let action = PopoverAction::PluginControl {
        plugin_id: pid.clone().into(),
        control: PluginControlId::Status(badge.id.clone().into()),
        action_id: action_id.clone().into(),
    };
    MenuNode::custom(
        badge.text.clone(),
        action,
        move |state: RowState, model, t, cx| {
            let row = content(row_shell(id.clone(), 32., 0., &state, model, t), t);
            probed(row, model, &pid, &badge.id, Some(&action_id), true, cx)
        },
    )
}

/// Development builds report where plugin rows were drawn so the UI harness can click them.
fn probed(
    row: gpui::Stateful<gpui::Div>,
    model: &Entity<WindowShell>,
    plugin_id: &str,
    control_id: &str,
    action_id: Option<&str>,
    status: bool,
    cx: &App,
) -> AnyElement {
    #[cfg(not(any(debug_assertions, feature = "devtools")))]
    let _ = (model, plugin_id, control_id, action_id, status, cx);
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let row = row.when_some(action_id, |row, action_id| {
        let probes = &model.read(cx).chrome.probes;
        row.relative().child(crate::ui::chrome::plugin_button_probe(
            if status {
                &probes.status_buttons
            } else {
                &probes.toolbar_overflow_buttons
            },
            plugin_id,
            control_id,
            action_id,
        ))
    });
    row.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{button_node, split_quality, status_node, waiting_buttons};
    use crate::ui::popover::{PopoverModel, PopoverSelection};

    #[test]
    fn only_buttons_without_room_on_the_bar_wait_in_the_panel() {
        assert_eq!(waiting_buttons(vec![1, 2, 3, 4], 2), [3, 4]);
        assert_eq!(waiting_buttons(vec![1, 2], 0), [1, 2]);
        assert!(waiting_buttons(vec![1, 2], 2).is_empty());
    }

    #[test]
    fn a_quality_label_keeps_its_codec_out_of_the_name() {
        assert_eq!(split_quality("1080P · HEVC"), ("1080P", Some("HEVC")));
        assert_eq!(split_quality("原画"), ("原画", None));
    }

    #[test]
    fn same_named_plugin_controls_keep_separate_focus() {
        let button = |id: &str| iris_api::ToolbarButton {
            id: id.into(),
            label: "Sync".into(),
            action_id: "sync".into(),
            ..Default::default()
        };
        let badge = iris_api::StatusBadge {
            id: "a".into(),
            text: "Sync".into(),
            action_id: Some("sync".into()),
            ..Default::default()
        };
        let model = PopoverModel(vec![
            button_node("p", button("a")),
            button_node("p", button("b")),
            button_node("q", button("a")),
            status_node("p", "P".into(), badge.clone()),
            status_node(
                "p",
                "P".into(),
                iris_api::StatusBadge {
                    action_id: None,
                    ..badge
                },
            ),
        ]);
        // The status without an action is shown but never focused.
        assert_eq!(model.entry_count(), 4);
        for ix in 0..model.entry_count() {
            let entry = model.entry_at(ix).unwrap();
            let selected = PopoverSelection {
                generation: 0,
                label: entry.label,
                action: entry.action,
            };
            assert_eq!(model.selected_index(&selected), Some(ix));
        }
    }
}
