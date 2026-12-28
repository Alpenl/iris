//! Standard selection popovers: playback speed, photo zoom, playback mode,
//! stream quality variants, and plugin toolbar/status overflow menus.

use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_core::locale::UiLocale;
use iris_core::player::SPEED_STEPS;
use iris_core::settings::OnEof;

use super::{
    POPOVER_ROW_PAD_X, PluginStatusRow, PopoverAction, PopoverModel, RenderScrollNode, ScrollNode,
    popover_header,
};
use crate::assets::Icon;
use crate::theme::{SPACE_SM, SPACE_XS, ThemeTokens};
use crate::ui::WindowShell;
use crate::ui::controls::playback_mode_icon;
use crate::ui::kit::IconSize;
use crate::ui::kit::form::{segmented, toggle};
use crate::ui::kit::list_row::{select_row, with_kb_focus_ring};
use crate::ui::kit::modal::menu_divider;
use crate::ui::kit::{ellipsis_text, hstack, icon, tip};
use crate::ui::plugin_ui::overlay::resolve_overlay_color;
use crate::ui::plugin_ui::plugin_icon_svg;
use crate::ui::strings::settings::media::{
    effective_on_eof_label, hold_right_speed_boost_copy, hold_speed_boost_rate_options,
};
use crate::ui::views::model_listener;

const VARIANTS_LIST_MAX_H: f32 = 240.;
const OVERFLOW_HEADER_PB: f32 = 2.;
const SPEED_HOLD_GAP: f32 = 6.;

pub(super) enum NeverStatic {}

pub(super) struct ValueRow {
    index: usize,
    active: bool,
}

pub(super) struct PlaybackModeRow {
    mode: OnEof,
    active: bool,
}

pub(super) enum VariantStatic {
    Empty,
}

pub(super) struct VariantRow {
    index: usize,
    active: bool,
}

type OverflowStatus<'a> = PluginStatusRow<&'a str, &'a iris_api::StatusBadge>;
type PluginOverflow<'a> = PopoverModel<PluginOverflowStatic<'a>, PluginOverflowAction<'a>>;

pub(super) enum PluginOverflowStatic<'a> {
    Header(&'static str),
    Divider,
    ReadOnlyStatus(OverflowStatus<'a>),
    Empty,
}

pub(super) enum PluginOverflowAction<'a> {
    Toolbar {
        plugin_id: &'a str,
        button: &'a iris_api::ToolbarButton,
    },
    Status(OverflowStatus<'a>),
}

fn build_speed_model_for_speed(current: f64) -> PopoverModel<NeverStatic, ValueRow> {
    let nodes = SPEED_STEPS
        .iter()
        .copied()
        .enumerate()
        .map(|(index, speed)| ScrollNode::Action {
            label: format!("{speed:.2}×").into(),
            action: PopoverAction::SetSpeed(speed),
            row: ValueRow {
                index,
                active: current == speed,
            },
        })
        .collect();
    PopoverModel::scroll_only(nodes)
}

pub(super) fn build_speed_model(m: &WindowShell) -> PopoverModel<NeverStatic, ValueRow> {
    build_speed_model_for_speed(m.playback_view().state().speed)
}

pub(super) fn build_photo_zoom_model(m: &WindowShell) -> PopoverModel<NeverStatic, ValueRow> {
    let fit = m.photo_fits_window();
    let width = m.active().image.fits_width();
    let mut nodes = vec![ScrollNode::Action {
        label: m.ui_locale().pick("适应窗口", "Fit to Window").into(),
        action: PopoverAction::dismiss("fit_image"),
        row: ValueRow {
            index: 0,
            active: fit,
        },
    }];
    let current = m.photo_pixel_scale(m.photo_backing_scale());
    for percent in [25, 50, 100, 200, 400, 800] {
        let scale = f64::from(percent) / 100.;
        if m.photo_view_at_scale(scale).is_none() {
            continue;
        }
        let label = if percent == 100 {
            "100% · 1:1".to_owned()
        } else {
            format!("{percent}%")
        };
        nodes.push(ScrollNode::Action {
            label: label.into(),
            action: PopoverAction::SetPhotoScale(scale),
            row: ValueRow {
                index: nodes.len(),
                active: !fit && !width && current.is_some_and(|s| (s - scale).abs() < 1e-9),
            },
        });
    }
    let loc = m.ui_locale();
    for (label, action, active, available) in [
        (
            loc.pick("适应宽度", "Fit to Width"),
            PopoverAction::FitPhotoWidth,
            width,
            m.photo_view_at_width().is_some(),
        ),
        (
            loc.pick("照片图库", "Photo Gallery"),
            PopoverAction::dismiss("photo_gallery"),
            m.gallery_open(),
            m.can_open_gallery(),
        ),
        (
            loc.pick("保持缩放和位置", "Keep Zoom & Pan"),
            PopoverAction::dismiss("photo_keep_view"),
            m.photos.keep_view,
            true,
        ),
        (
            loc.pick("并排比较", "Compare Photos"),
            PopoverAction::dismiss("photo_compare"),
            m.photos.comparing(),
            m.photos.comparing() || m.can_compare_photos(),
        ),
    ] {
        if available {
            nodes.push(ScrollNode::Action {
                label: label.into(),
                action,
                row: ValueRow {
                    index: nodes.len(),
                    active,
                },
            });
        }
    }
    PopoverModel::scroll_only(nodes)
}

pub(super) fn build_playback_mode_model(
    m: &WindowShell,
) -> PopoverModel<NeverStatic, PlaybackModeRow> {
    let loc = m.ui_locale();
    let current = m.app.effective_playback_mode();
    let in_queue = m.app.is_queue_active_for_current();
    let nodes = OnEof::ALL
        .into_iter()
        .map(|mode| ScrollNode::Action {
            label: effective_on_eof_label(loc, mode, in_queue).into(),
            action: PopoverAction::SetPlaybackMode(mode),
            row: PlaybackModeRow {
                mode,
                active: current == mode,
            },
        })
        .collect();
    PopoverModel::scroll_only(nodes)
}

pub(super) fn build_variants_model(m: &WindowShell) -> PopoverModel<VariantStatic, VariantRow> {
    let Some(meta) = m.app.switchable_stream() else {
        return PopoverModel::scroll_only(vec![ScrollNode::Static(VariantStatic::Empty)]);
    };
    let active_var = meta.reported_variant_index();
    let nodes = meta
        .variants
        .iter()
        .enumerate()
        .map(|(index, v)| {
            let active = active_var == Some(index);
            ScrollNode::Action {
                label: v.label.clone().into(),
                action: PopoverAction::SelectVariant(v.id.clone()),
                row: VariantRow { index, active },
            }
        })
        .collect();
    PopoverModel::scroll_only(nodes)
}

fn build_plugin_overflow_model_from_items<'a>(
    toolbar_items: Vec<(&'a str, &'a iris_api::ToolbarButton)>,
    status_items: Vec<(&'a str, &'a iris_api::StatusBadge)>,
    loc: UiLocale,
) -> (&'static str, PluginOverflow<'a>) {
    let has_tb = !toolbar_items.is_empty();
    let has_st = !status_items.is_empty();
    let has_both = has_tb && has_st;

    let header_title = match (has_tb, has_st) {
        (true, true) => loc.pick("更多插件操作与状态", "More Plugin Actions & Status"),
        (false, true) => loc.pick("插件状态", "Plugin Status"),
        _ => loc.pick("更多插件操作", "More Plugin Actions"),
    };

    let headers = if has_both { 3 } else { 0 };
    let mut nodes = Vec::with_capacity(toolbar_items.len() + status_items.len() + headers);
    if has_both {
        nodes.push(ScrollNode::Static(PluginOverflowStatic::Header(
            loc.pick("工具栏操作", "Toolbar Actions"),
        )));
    }
    for (plugin_id, button) in toolbar_items {
        nodes.push(ScrollNode::Action {
            label: SharedString::from(&button.label),
            action: PopoverAction::plugin_toolbar(plugin_id, button),
            row: PluginOverflowAction::Toolbar { plugin_id, button },
        });
    }
    if has_both {
        nodes.push(ScrollNode::Static(PluginOverflowStatic::Divider));
        nodes.push(ScrollNode::Static(PluginOverflowStatic::Header(
            loc.pick("插件状态", "Plugin Status"),
        )));
    }
    for (plugin_id, badge) in status_items {
        nodes.push(PluginStatusRow { plugin_id, badge }.into_node(
            PluginOverflowStatic::ReadOnlyStatus,
            PluginOverflowAction::Status,
        ));
    }
    if nodes.is_empty() {
        nodes.push(ScrollNode::Static(PluginOverflowStatic::Empty));
    }
    (header_title, PopoverModel::scroll_only(nodes))
}

// Hidden groups already live in More and must not leak into another slot's +N.
fn inline_plugin_overflow<T>(items: Vec<T>, inline: Option<usize>) -> Vec<T> {
    let visible = inline.unwrap_or(items.len());
    items.into_iter().skip(visible).collect()
}

pub(super) fn build_plugin_overflow_model<'a>(
    m: &'a WindowShell,
    window: &Window,
) -> (&'static str, PluginOverflow<'a>) {
    let layout = m.current_dock_visibility(window);
    let toolbar_items = inline_plugin_overflow(
        m.visible_toolbar_buttons(),
        layout.and_then(|v| v.toolbar_inline),
    );
    let status_items = inline_plugin_overflow(
        m.visible_status_badges(),
        layout.and_then(|v| v.status_inline),
    );
    build_plugin_overflow_model_from_items(toolbar_items, status_items, m.ui_locale())
}

fn render_value_list(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    values: PopoverModel<NeverStatic, ValueRow>,
    list_id: &'static str,
    row_id: &'static str,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let focused = values.focused_index(m);
    let scroll_nodes = values.into_render_parts(focused).scroll;
    let rows = scroll_nodes.into_iter().map(|node| match node {
        RenderScrollNode::Action(item) => {
            let action = item.action;
            select_row(
                (row_id, item.row.index),
                item.label,
                None,
                item.row.active,
                item.kb_focused,
                true,
                t,
                cx,
            )
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.execute_popover_action(action.clone(), w, cx);
            }))
        }
        RenderScrollNode::Static(never) => match never {},
    });

    div()
        .id(list_id)
        .w_full()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&m.overlays.menu_scroll)
        .py(px(SPACE_XS))
        .flex()
        .flex_col()
        .children(rows)
}

pub(super) fn render_value_popover(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let values = build_photo_zoom_model(m);

    div()
        .w_full()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(popover_header(
            loc.pick("缩放比例", "Photo Zoom"),
            m.paired_key_hint("zoom_out", "zoom_in"),
            t,
            cx,
        ))
        .child(render_value_list(
            model,
            m,
            values,
            "photo-zoom-list",
            "photo-zoom-option",
            t,
            cx,
        ))
}

pub(super) fn render_speed_popover(
    model: &Entity<WindowShell>,
    speed_model: PopoverModel<NeverStatic, ValueRow>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let hold_right_enabled = m.settings().hold_right_speed_boost;
    let hold_rate = m.settings().hold_speed_boost_rate;
    let (hold_title, hold_hint) = hold_right_speed_boost_copy(loc, &m.hold_seek_key_label());
    let rate_opts = hold_speed_boost_rate_options();

    div()
        .w_full()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(popover_header(
            loc.pick("播放速度", "Playback Speed"),
            m.paired_key_hint("speed_down", "speed_up")
                .map(|keys| format!("{} {keys}", loc.pick("调速", "Adjust")).into()),
            t,
            cx,
        ))
        .child(render_value_list(
            model,
            m,
            speed_model,
            "speed-list",
            "speed-opt",
            t,
            cx,
        ))
        .child(
            div()
                .id("speed-hold-boost")
                .w_full()
                .flex_none()
                .border_t_1()
                .border_color(t.line)
                .px(px(POPOVER_ROW_PAD_X))
                .py(px(SPACE_SM))
                .flex()
                .flex_col()
                .gap(px(SPEED_HOLD_GAP))
                .child(
                    div()
                        .id("speed-hold-toggle-row")
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(SPACE_SM))
                        .tooltip(tip(hold_hint, None))
                        .child(
                            ellipsis_text(hold_title)
                                .flex_1()
                                .text_size(t.text_sm)
                                .text_color(if hold_right_enabled {
                                    t.text
                                } else {
                                    t.text_dim
                                }),
                        )
                        .child(toggle(
                            "speed-hold-right-toggle",
                            hold_right_enabled,
                            t,
                            None,
                            model_listener(model, |this, &next, _, cx| {
                                let wb = this.app.workbench_mut().set_hold_right_speed_boost(next);
                                this.apply_workbench_changes(wb, None, cx);
                            }),
                        )),
                )
                .child(
                    segmented(
                        "speed-hold-rate",
                        &rate_opts,
                        hold_rate,
                        t,
                        model,
                        |this, val, _, cx| {
                            let wb = this.app.workbench_mut().set_hold_speed_boost_rate(val);
                            this.apply_workbench_changes(wb, None, cx);
                        },
                    )
                    .w_full(),
                ),
        )
}

pub(super) fn render_playback_mode_popover(
    model: &Entity<WindowShell>,
    mode_model: PopoverModel<NeverStatic, PlaybackModeRow>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let focused_ix = mode_model.focused_index(m);
    let mode_hint = m
        .key_hint("cycle_playback_mode")
        .map(|key| format!("{} {key}", loc.pick("轮换", "Cycle")).into());
    let scroll_nodes = mode_model.into_render_parts(focused_ix).scroll;
    let rows = scroll_nodes.into_iter().map(|node| match node {
        RenderScrollNode::Action(item) => {
            let action = item.action;
            let active = item.row.active;
            let glyph = playback_mode_icon(item.row.mode);
            with_kb_focus_ring(
                div()
                    .id(("playback-mode-opt", item.row.mode as usize))
                    .h(t.row_h)
                    .w_full()
                    .flex_none()
                    .px(px(POPOVER_ROW_PAD_X))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_SM))
                    .cursor_pointer()
                    .text_size(t.text_md)
                    .when(active, |d| d.bg(t.selected).text_color(t.text))
                    .when(!active, |d| {
                        d.text_color(t.text_muted)
                            .hover(|s| s.bg(t.hover).text_color(t.text))
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        hstack(SPACE_SM)
                            .flex_1()
                            .min_w_0()
                            .child(icon(
                                glyph,
                                IconSize::Sm,
                                if active { t.accent } else { t.text_dim },
                                t,
                            ))
                            .child(ellipsis_text(item.label).flex_1()),
                    )
                    .when(active, |d| {
                        d.child(icon(Icon::Check, IconSize::Sm, t.accent, t))
                    }),
                item.kb_focused,
                t,
            )
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.execute_popover_action(action.clone(), w, cx);
            }))
        }
        RenderScrollNode::Static(never) => match never {},
    });

    div()
        .w_full()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(popover_header(
            loc.pick("播放模式", "Playback Mode"),
            mode_hint,
            t,
            cx,
        ))
        .child(
            div()
                .id("playback-mode-list")
                .w_full()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&m.overlays.menu_scroll)
                .py(px(SPACE_XS))
                .flex()
                .flex_col()
                .children(rows),
        )
}

pub(super) fn render_variants_popover(
    model: &Entity<WindowShell>,
    variants_model: PopoverModel<VariantStatic, VariantRow>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let focused_ix = variants_model.focused_index(m);
    let scroll_nodes = variants_model.into_render_parts(focused_ix).scroll;
    let rows: Vec<AnyElement> = scroll_nodes
        .into_iter()
        .map(|node| match node {
            RenderScrollNode::Action(item) => {
                let action = item.action;
                select_row(
                    ("variant-opt", item.row.index),
                    item.label,
                    None,
                    item.row.active,
                    item.kb_focused,
                    true,
                    t,
                    cx,
                )
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.execute_popover_action(action.clone(), w, cx);
                }))
                .into_any_element()
            }
            RenderScrollNode::Static(VariantStatic::Empty) => div()
                .px(px(POPOVER_ROW_PAD_X))
                .py(px(SPACE_SM))
                .text_size(t.text_sm)
                .text_color(t.text_faint)
                .child(loc.pick(
                    "当前流没有可切换的清晰度档位",
                    "No switchable quality variants for this stream",
                ))
                .into_any_element(),
        })
        .collect();

    div()
        .w_full()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(popover_header(
            loc.pick("清晰度与线路", "Quality & Stream"),
            None,
            t,
            cx,
        ))
        .child(
            div()
                .id("variants-list")
                .w_full()
                .flex_1()
                .min_h_0()
                .max_h(px(VARIANTS_LIST_MAX_H))
                .overflow_y_scroll()
                .track_scroll(&m.overlays.menu_scroll)
                .py(px(SPACE_XS))
                .flex()
                .flex_col()
                .children(rows),
        )
}

fn plugin_overflow_section_header(title: &'static str, t: ThemeTokens) -> AnyElement {
    div()
        .w_full()
        .px(px(POPOVER_ROW_PAD_X))
        .pt(px(SPACE_XS))
        .pb(px(OVERFLOW_HEADER_PB))
        .text_size(t.text_xs)
        .text_color(t.text_faint)
        .child(title)
        .into_any_element()
}

fn render_plugin_overflow_toolbar_row(
    model: &Entity<WindowShell>,
    #[cfg(any(debug_assertions, feature = "devtools"))] m: &WindowShell,
    #[cfg(not(any(debug_assertions, feature = "devtools")))] _m: &WindowShell,
    item: super::RenderAction<(&str, &iris_api::ToolbarButton)>,
    t: ThemeTokens,
) -> AnyElement {
    let action = item.action;
    let (plugin_id, button) = item.row;
    let active_accent = button.active || button.accent;
    let custom_col = button
        .color
        .as_ref()
        .map(|c| resolve_overlay_color(c, 1.0, t));
    let text_col = custom_col.unwrap_or(if active_accent { t.accent } else { t.text });
    let icon_col = custom_col.unwrap_or(if active_accent { t.accent } else { t.text_dim });
    let icon_path = button
        .icon
        .as_deref()
        .and_then(crate::assets::custom_icon_path)
        .unwrap_or_else(|| crate::assets::icon_path(Icon::Puzzle));
    let stable_id = SharedString::from(format!("plugin-tb-ov:{plugin_id}:{}", button.id));
    let row = div().id(stable_id);
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let row = row.relative().child(crate::ui::chrome::plugin_button_probe(
        &m.chrome.probes.toolbar_overflow_buttons,
        plugin_id,
        &button.id,
        &button.action_id,
    ));
    with_kb_focus_ring(
        row.h(t.row_h)
            .w_full()
            .px(px(POPOVER_ROW_PAD_X))
            .flex()
            .items_center()
            .gap(px(SPACE_SM))
            .rounded(t.radius_sm)
            .cursor_pointer()
            .text_size(t.text_md)
            .text_color(text_col)
            .hover(|s| s.bg(t.hover))
            .active(|s| s.bg(t.selected))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when_some(
                button.tooltip.as_deref().filter(|s| !s.is_empty()),
                |d, tip_str| d.tooltip(tip(tip_str, None)),
            )
            .child(plugin_icon_svg(icon_path, t.icon_sm, icon_col))
            .child(ellipsis_text(item.label).flex_1()),
        item.kb_focused,
        t,
    )
    .on_click(model_listener(model, move |this, _, w, cx| {
        this.execute_popover_action(action.clone(), w, cx);
    }))
    .into_any_element()
}

pub(super) fn render_plugin_overflow_popover(
    model: &Entity<WindowShell>,
    header_title: &'static str,
    overflow_model: PluginOverflow<'_>,
    t: ThemeTokens,
    cx: &App,
) -> gpui::Div {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let focused_ix = overflow_model.focused_index(m);
    let scroll_nodes = overflow_model.into_render_parts(focused_ix).scroll;

    let children: Vec<AnyElement> = scroll_nodes
        .into_iter()
        .map(|node| match node {
            RenderScrollNode::Static(PluginOverflowStatic::Header(title)) => {
                plugin_overflow_section_header(title, t)
            }
            RenderScrollNode::Static(PluginOverflowStatic::Divider) => {
                menu_divider(t).into_any_element()
            }
            RenderScrollNode::Static(PluginOverflowStatic::Empty) => div()
                .px(px(SPACE_SM))
                .py(px(SPACE_SM))
                .text_size(t.text_sm)
                .text_color(t.text_faint)
                .child(loc.pick("没有更多插件项", "No overflow plugin items"))
                .into_any_element(),
            RenderScrollNode::Static(PluginOverflowStatic::ReadOnlyStatus(row)) => {
                row.render(model, None, t, cx)
            }
            RenderScrollNode::Action(item) => match item.row {
                PluginOverflowAction::Toolbar { plugin_id, button } => {
                    render_plugin_overflow_toolbar_row(
                        model,
                        m,
                        super::RenderAction {
                            label: item.label,
                            action: item.action,
                            kb_focused: item.kb_focused,
                            row: (plugin_id, button),
                        },
                        t,
                    )
                }
                PluginOverflowAction::Status(row) => {
                    row.render(model, Some((item.action, item.kb_focused)), t, cx)
                }
            },
        })
        .collect();

    div()
        .w_full()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(popover_header(header_title, None, t, cx))
        .child(
            div()
                .id("plugin-overflow-list")
                .w_full()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&m.overlays.menu_scroll)
                .p(px(SPACE_XS))
                .flex()
                .flex_col()
                .children(children),
        )
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, ScrollDelta, ScrollEvent, point};
    use iris_api::{StatusBadge, ToolbarButton};
    use iris_app::WorkbenchController;
    use iris_core::keymap::Keymap;
    use iris_core::locale::UiLocale;
    use iris_core::player::{SPEED_STEPS, SubtitleSlot, step_speed};
    use iris_core::settings::{HoldSpeedBoostRate, Settings, UiSize};

    use super::{
        build_plugin_overflow_model_from_items, build_speed_model_for_speed,
        hold_right_speed_boost_copy,
    };
    use crate::theme::ThemeTokens;
    use crate::ui::kit::form::{segmented, toggle};
    use crate::ui::popover::{
        FixedAction, PopoverAction, PopoverModel, PopoverSelection, RenderScrollNode, ScrollNode,
        kb_bar_from_model,
    };
    use crate::ui::state::{ScrubState, WheelTarget};
    use crate::ui::strings::settings::media::hold_speed_boost_rate_options;

    #[test]
    fn speed_popover_model_covers_all_normal_steps_and_active_highlight() {
        let model = build_speed_model_for_speed(1.0);
        let entries = model.entries();
        assert_eq!(entries.len(), SPEED_STEPS.len());
        for (i, (entry, &speed)) in entries.iter().zip(SPEED_STEPS).enumerate() {
            assert_eq!(entry.label.as_ref(), format!("{speed:.2}×"));
            assert_eq!(entry.action, PopoverAction::SetSpeed(speed));
            assert_eq!(entry.scroll_child, Some(i));
        }

        // Exact step matches mark only that row active; custom fine speeds mark none.
        for target in [0.25, 1.0, 2.5, 4.0] {
            let parts = build_speed_model_for_speed(target).into_render_parts(None);
            let active: Vec<f64> = parts
                .scroll
                .into_iter()
                .filter_map(|node| match node {
                    RenderScrollNode::Action(item) if item.row.active => match item.action {
                        PopoverAction::SetSpeed(s) => Some(s),
                        _ => None,
                    },
                    _ => None,
                })
                .collect();
            assert_eq!(active, vec![target]);
        }
        for speed in [0.99, 1.01, 1.10] {
            let custom_parts = build_speed_model_for_speed(speed).into_render_parts(None);
            assert!(custom_parts.scroll.into_iter().all(|node| match node {
                RenderScrollNode::Action(item) => !item.row.active,
                RenderScrollNode::Static(never) => match never {},
            }));
        }
    }

    #[test]
    fn speed_popover_hold_boost_controls_and_speed_button_wheel_stay_independent() {
        assert_eq!(
            hold_right_speed_boost_copy(UiLocale::ZhHans, "→").0,
            "长按 → 临时倍速"
        );
        assert_eq!(
            hold_right_speed_boost_copy(UiLocale::En, "G / F8").0,
            "Hold G / F8 to Boost"
        );

        let (label, hint) = hold_right_speed_boost_copy(UiLocale::En, "");
        assert!(!label.contains('→'));
        assert!(hint.contains("unmodified"));

        let opts = hold_speed_boost_rate_options();
        assert_eq!(
            opts,
            [
                ("2×", HoldSpeedBoostRate::Two),
                ("2.5×", HoldSpeedBoostRate::TwoPointFive),
                ("3×", HoldSpeedBoostRate::Three),
            ]
        );

        // Toggle + rate updates go through WorkbenchController without touching normal speed.
        let mut wb = WorkbenchController::new(Settings::default(), Keymap::default());
        assert!(!wb.settings().hold_right_speed_boost);
        assert_eq!(
            wb.settings().hold_speed_boost_rate,
            HoldSpeedBoostRate::Three
        );
        assert!(wb.set_hold_right_speed_boost(true).changed);
        assert!(!wb.set_hold_right_speed_boost(true).changed);
        assert!(wb.settings().hold_right_speed_boost);
        assert!(
            wb.set_hold_speed_boost_rate(HoldSpeedBoostRate::Two)
                .changed
        );
        assert_eq!(wb.settings().hold_speed_boost_rate, HoldSpeedBoostRate::Two);
        assert!(
            !wb.set_hold_speed_boost_rate(HoldSpeedBoostRate::Two)
                .changed
        );
        assert!(
            wb.set_hold_speed_boost_rate(HoldSpeedBoostRate::TwoPointFive)
                .changed
        );
        assert_eq!(
            wb.settings().hold_speed_boost_rate,
            HoldSpeedBoostRate::TwoPointFive
        );

        // Mouse wheel over SpeedButton continues stepping ONLY normal playback speed.
        let mut scrub = ScrubState::default();
        let wheel_up = ScrollEvent {
            delta: ScrollDelta::Lines(point(0., 1.)),
            ..Default::default()
        };
        let delta = scrub.wheel_delta(&wheel_up, WheelTarget::SpeedButton) as isize;
        assert_eq!(delta, 1);
        assert!((step_speed(1.0, delta.signum()) - 1.25).abs() < 1e-9);
        assert_eq!(
            wb.settings().hold_speed_boost_rate,
            HoldSpeedBoostRate::TwoPointFive
        );
        assert!(wb.settings().hold_right_speed_boost);

        // Hold controls construct cleanly across all 4 UiSize tiers.
        crate::with_test_app(|cx| {
            let entity = cx.new(|_| ());
            for size in UiSize::ALL {
                let t = ThemeTokens::resolve_scaled("graphite", None, size);
                for enabled in [false, true] {
                    let _ = toggle("speed-hold-right-toggle", enabled, t, None, |_, _, _| {});
                }
                for rate in HoldSpeedBoostRate::ALL {
                    let _ = segmented("speed-hold-rate", &opts, rate, t, &entity, |_, _, _, _| {});
                }
            }
        });
    }

    fn dummy_button(id: &str) -> ToolbarButton {
        ToolbarButton {
            portrait_rail: false,
            id: id.into(),
            label: id.into(),
            icon: None,
            tooltip: None,
            action_id: format!("act:{id}"),
            active: false,
            accent: false,
            color: None,
        }
    }

    fn dummy_badge(id: &str, actionable: bool) -> StatusBadge {
        StatusBadge {
            id: id.into(),
            text: id.into(),
            tooltip: None,
            accent: false,
            color: None,
            action_id: actionable.then(|| format!("st:{id}")),
        }
    }

    #[test]
    fn same_named_plugin_controls_keep_their_own_focus_across_menu_changes() {
        let a = dummy_button("a");
        let b = ToolbarButton {
            id: "b".into(),
            ..a.clone()
        };
        let badge = StatusBadge {
            text: a.label.clone(),
            action_id: Some(a.action_id.clone()),
            ..dummy_badge("a", true)
        };
        let overflow = |buttons| {
            build_plugin_overflow_model_from_items(buttons, vec![("p", &badge)], UiLocale::En).1
        };
        let original = overflow(vec![("p", &a), ("p", &b), ("q", &a)]);
        let selections = original
            .entries()
            .into_iter()
            .map(|e| PopoverSelection {
                generation: 1,
                label: e.label,
                action: e.action,
            })
            .collect::<Vec<_>>();
        let reordered = overflow(vec![("q", &a), ("p", &b), ("p", &a)]);
        let removed = overflow(vec![("p", &b), ("q", &a)]);
        for (i, selected) in selections.iter().enumerate() {
            assert_eq!(original.selected_index(selected), Some(i));
            assert_eq!(reordered.selected_index(selected), Some([2, 1, 0, 3][i]));
        }
        assert_eq!(removed.selected_index(&selections[0]), None);
        assert_eq!(removed.selected_index(&selections[3]), Some(2));
    }

    #[test]
    fn plugin_overflow_model_aligns_scroll_indices_with_direct_dom_children() {
        let scroll_indices = |toolbar: &[ToolbarButton], status: &[StatusBadge]| {
            let (_, m) = build_plugin_overflow_model_from_items(
                toolbar.iter().map(|b| ("demo.plugin", b)).collect(),
                status.iter().map(|b| ("demo.plugin", b)).collect(),
                UiLocale::En,
            );
            m.entries()
                .into_iter()
                .map(|e| e.scroll_child)
                .collect::<Vec<_>>()
        };
        // Toolbar only: direct children 0..3.
        let scroll_ix = scroll_indices(
            &[dummy_button("a"), dummy_button("b"), dummy_button("c")],
            &[],
        );
        assert_eq!(scroll_ix, vec![Some(0), Some(1), Some(2)]);

        // Statuses only (mixed clickable & read-only): children 0, 1, 2 -> actionable at 0 and 2.
        let scroll_ix = scroll_indices(
            &[],
            &[
                dummy_badge("s0", true),
                dummy_badge("s1", false),
                dummy_badge("s2", true),
            ],
        );
        assert_eq!(scroll_ix, vec![Some(0), Some(2)]);

        // Both toolbar (2) and statuses (3):
        // 0: Toolbar header, 1..=2: toolbar rows, 3: divider, 4: Status header, 5..=7: status rows.
        let scroll_ix = scroll_indices(
            &[dummy_button("t0"), dummy_button("t1")],
            &[
                dummy_badge("s0", false),
                dummy_badge("s1", true),
                dummy_badge("s2", true),
            ],
        );
        assert_eq!(scroll_ix, vec![Some(1), Some(2), Some(6), Some(7)]);

        // Empty: static placeholder produces zero keyboard entries.
        let (_, m) = build_plugin_overflow_model_from_items(Vec::new(), Vec::new(), UiLocale::En);
        assert!(m.entries().is_empty());
        assert_eq!(m.scroll_nodes.len(), 1);
        assert_eq!(kb_bar_from_model(Some(0), &m), None);

        // Verify zero-alloc kb_bar_from_model across leading, scrolled (with statics), trailing & clamp.
        let model = PopoverModel {
            leading_fixed: vec![FixedAction {
                label: "Lead".into(),
                action: PopoverAction::SelectSubtitle(9),
                row: (),
            }],
            scroll_nodes: vec![
                ScrollNode::Static(()),
                ScrollNode::Action {
                    label: "Mid0".into(),
                    action: PopoverAction::SelectSubtitle(1),
                    row: (),
                },
                ScrollNode::Static(()),
                ScrollNode::Action {
                    label: "Mid1".into(),
                    action: PopoverAction::SelectSubtitle(2),
                    row: (),
                },
            ],
            trailing_fixed: vec![FixedAction {
                label: "Trail".into(),
                action: PopoverAction::LoadExternalSubtitle(SubtitleSlot::Primary),
                row: (),
            }],
        };
        assert_eq!(kb_bar_from_model(None, &model), None);
        assert_eq!(
            kb_bar_from_model(Some(0), &model),
            Some((0, 4, "Lead".into()))
        );
        assert_eq!(
            kb_bar_from_model(Some(1), &model),
            Some((1, 4, "Mid0".into()))
        );
        assert_eq!(
            kb_bar_from_model(Some(2), &model),
            Some((2, 4, "Mid1".into()))
        );
        assert_eq!(
            kb_bar_from_model(Some(3), &model),
            Some((3, 4, "Trail".into()))
        );
        assert_eq!(
            kb_bar_from_model(Some(99), &model),
            Some((3, 4, "Trail".into()))
        );
    }
}
