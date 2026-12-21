//! Layout container renderer (`Flow`, `Pages`, virtualized `List`/`Grid`, `Viewport`, `Slot`,
//! `Text`, and Flow `Button`) plus host-trusted `"graphite"` consent & guard modals.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AccessibleAction, AnyElement, App, Bounds, Context, Entity, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseUpEvent, ObjectFit, ParentElement, Pixels,
    Role, SharedString, StatefulInteractiveElement, Styled, StyledImage, Window, div, fill, img,
    point, prelude::FluentBuilder, px, svg,
};
use iris_api::v2::SubtitleTransferMode;
use iris_api::{
    ButtonShape, Color, FlowDirection, ImageBindSpec, SourceEntryKind, TextFormat, TextSpec,
    ViewAction, ViewBinding, ViewNode,
};
use iris_app::{ButtonReleaseOutcome, CatalogPaginationError};
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;

use super::super::kit::form::chip_button;
use super::super::kit::{
    IconSize, ellipsis_text, hstack, icon as kit_icon,
    modal::{ModalCallback, ModalShellSpec, modal_shell},
    section_label, surface_card, vstack,
};
use super::super::plugin_runtime::{format_digest_chunks, meta_field as meta_line};
use super::super::views::model_listener;
use super::super::{IrisWindow, TitlebarState, WindowShell};
use super::{
    ItemBindContext, WorkbenchRenderCtx, canvas, compute_button_meaning, resolve_button_icon_uri,
    resolve_localized_text, resolve_view_color,
};
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};

/// Responsive `Flow` breakpoint: switches to `Column` strictly when `allocated_width < compact_below`
/// (`560.0` stays `Row`, `559.0` switches to `Column`).
pub(super) fn effective_flow_direction(
    direction: FlowDirection,
    compact_below: Option<f32>,
    allocated_width: f32,
) -> FlowDirection {
    if let Some(threshold) = compact_below
        && threshold.is_finite()
        && allocated_width.is_finite()
        && allocated_width < threshold
    {
        FlowDirection::Column
    } else {
        direction
    }
}

/// Recursively renders any of the 13 declarative [`ViewNode`] variants inside a main workbench window.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_view_node(
    model: &Entity<WindowShell>,
    rctx: &WorkbenchRenderCtx,
    node: &ViewNode,
    item: Option<&ItemBindContext>,
    fill_parent: bool,
    allocated_w: f32,
    allocated_h: f32,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let t = rctx.tokens;
    match node {
        ViewNode::Canvas {
            id,
            size,
            background,
            children,
        } => canvas::render_canvas(
            model,
            rctx,
            id.as_deref(),
            *size,
            background.as_ref(),
            children,
            allocated_w,
            allocated_h,
            cx,
        ),
        ViewNode::Flow {
            id,
            direction,
            compact_below,
            gap,
            padding,
            background,
            children,
        } => render_flow(
            model,
            rctx,
            id.as_deref(),
            *direction,
            *compact_below,
            gap.unwrap_or(0.0),
            padding.unwrap_or(0.0),
            background.as_ref(),
            children,
            item,
            fill_parent,
            allocated_w,
            allocated_h,
            window,
            cx,
        ),
        ViewNode::Pages {
            id,
            start,
            children,
        } => render_pages(
            model,
            rctx,
            id.as_deref(),
            start,
            children,
            allocated_w,
            allocated_h,
            window,
            cx,
        ),
        ViewNode::List {
            id,
            bind,
            item: item_tpl,
        } => render_list(
            model,
            rctx,
            id,
            *bind,
            item_tpl,
            allocated_w,
            allocated_h,
            window,
            cx,
        ),
        ViewNode::Grid {
            id,
            bind,
            min_column_width,
            gap,
            prefetch_rows,
            item: item_tpl,
        } => render_grid(
            model,
            rctx,
            id,
            *bind,
            *min_column_width,
            *gap,
            prefetch_rows.unwrap_or(1),
            item_tpl,
            allocated_w,
            allocated_h,
            window,
            cx,
        ),
        ViewNode::Range {
            id,
            shape,
            hit_width,
            ..
        } => {
            let size = canvas::flow_range_size(shape, *hit_width, allocated_w);
            canvas::render_canvas(
                model,
                rctx,
                Some(id),
                size,
                None,
                std::slice::from_ref(node),
                allocated_w,
                size[1],
                cx,
            )
        }
        ViewNode::Button {
            id,
            action,
            target,
            label,
            image,
            shape,
            fill,
            foreground,
            icon,
        } => render_flow_button(
            model,
            rctx,
            id,
            *action,
            target.as_deref(),
            label.as_ref(),
            image.as_ref(),
            shape.as_ref(),
            fill.as_ref(),
            foreground.as_ref(),
            icon.as_deref(),
            item,
            allocated_w,
            window,
            cx,
        ),
        ViewNode::Text {
            id,
            bind,
            value,
            message_key,
            format,
            foreground,
            font_size,
            ..
        } => render_text_node(
            model,
            rctx,
            id.as_deref(),
            *bind,
            value.as_deref(),
            message_key.as_deref(),
            *format,
            foreground.as_ref(),
            *font_size,
            item,
            cx,
        ),
        ViewNode::Viewport { id } => {
            // Embeds the window's single Viewport WITHOUT creating a new Session.
            div()
                .id(SharedString::from(format!(
                    "wb-viewport-{}-{id}",
                    rctx.workbench_instance_id.0
                )))
                .flex_1()
                .min_w(px(0.))
                .min_h(px(0.))
                .w_full()
                .flex()
                .flex_col()
                .child(super::super::viewport::render_viewport(model, window, cx))
                .into_any_element()
        }
        ViewNode::Slot { id, accept } => render_slot(
            model,
            rctx,
            id,
            accept,
            allocated_w,
            allocated_h,
            window,
            cx,
        ),
        ViewNode::Region { id, fallback } => {
            canvas::render_flow_region(model, rctx, id, fallback, allocated_w, cx)
        }
        ViewNode::SvgDecor {
            id,
            asset,
            size,
            tint,
            rotate_clock,
            ..
        } => {
            let sz = size.unwrap_or([48.0, 48.0]);
            let single = [ViewNode::SvgDecor {
                id: id.clone(),
                asset: asset.clone(),
                center: Some([sz[0] * 0.5, sz[1] * 0.5]),
                size: Some(sz),
                tint: tint.clone(),
                rotate_clock: rotate_clock.clone(),
            }];
            canvas::render_canvas(
                model,
                rctx,
                id.as_deref(),
                sz,
                None,
                &single,
                sz[0],
                sz[1],
                cx,
            )
        }
        ViewNode::Line {
            x1,
            y1,
            x2,
            y2,
            width,
            color,
        } => canvas::render_flow_line(*x1, *y1, *x2, *y2, *width, color, t),
    }
}

/// Renders a read-only auxiliary view tree (e.g. `assets/lyrics.json`) from parent `PlaybackView`.
pub(super) fn render_auxiliary_view_node(
    shell: &WindowShell,
    rctx: &WorkbenchRenderCtx,
    node: &ViewNode,
    allocated_w: f32,
) -> AnyElement {
    let t = rctx.tokens;
    match node {
        ViewNode::Flow {
            id,
            direction,
            compact_below,
            gap,
            padding,
            background,
            children,
        } => {
            let eff_dir = effective_flow_direction(*direction, *compact_below, allocated_w);
            let pad = padding.unwrap_or(0.0).max(0.0);
            let inner_w = (allocated_w - pad * 2.0).max(1.0);
            let bg = background
                .as_ref()
                .map(|c| resolve_view_color(Some(c), t.window_bg, t));
            let mut container = div()
                .id(SharedString::from(format!(
                    "wb-aux-flow-{}-{}",
                    rctx.workbench_instance_id.0,
                    id.as_deref().unwrap_or("root")
                )))
                .flex_1()
                .min_w(px(0.))
                .min_h(px(0.))
                .size_full()
                .flex()
                .gap(px(gap.unwrap_or(0.0).max(0.0)))
                .p(px(pad))
                .when_some(bg, |d, color| d.bg(color));
            container = match eff_dir {
                FlowDirection::Row => container.flex_row().items_center(),
                FlowDirection::Column => container.flex_col(),
            };
            container
                .children(
                    children
                        .iter()
                        .map(|c| render_auxiliary_view_node(shell, rctx, c, inner_w)),
                )
                .into_any_element()
        }
        ViewNode::Text {
            id,
            bind,
            value,
            message_key,
            format,
            foreground,
            font_size,
            ..
        } => {
            let spec = TextSpec {
                bind: *bind,
                value: value.clone(),
                message_key: message_key.clone(),
            };
            let text = resolve_localized_text(shell, rctx, &spec, None, *format);
            let fg = resolve_view_color(foreground.as_ref(), t.text, t);
            let sz = font_size.unwrap_or(14.0);
            div()
                .id(SharedString::from(format!(
                    "wb-aux-text-{}-{}",
                    rctx.workbench_instance_id.0,
                    id.as_deref().unwrap_or("t")
                )))
                .w_full()
                .min_w(px(0.))
                .text_size(px(sz))
                .text_color(fg)
                .child(text)
                .into_any_element()
        }
        ViewNode::Line {
            x1,
            y1,
            x2,
            y2,
            width,
            color,
        } => canvas::render_flow_line(*x1, *y1, *x2, *y2, *width, color, t),
        _ => div().into_any_element(),
    }
}

/// Partition the background without overlapping translucent strips.
fn background_outside_video(bounds: Bounds<Pixels>, video: Bounds<Pixels>) -> [Bounds<Pixels>; 4] {
    let clip = bounds.intersect(&video);
    if clip.is_empty() {
        return [
            bounds,
            Bounds::default(),
            Bounds::default(),
            Bounds::default(),
        ];
    }
    [
        Bounds::from_corners(bounds.origin, point(bounds.right(), clip.top())),
        Bounds::from_corners(point(bounds.left(), clip.bottom()), bounds.bottom_right()),
        Bounds::from_corners(point(bounds.left(), clip.top()), clip.bottom_left()),
        Bounds::from_corners(clip.top_right(), point(bounds.right(), clip.bottom())),
    ]
}

#[allow(clippy::too_many_arguments)]
fn render_flow(
    model: &Entity<WindowShell>,
    rctx: &WorkbenchRenderCtx,
    id: Option<&str>,
    direction: FlowDirection,
    compact_below: Option<f32>,
    gap: f32,
    padding: f32,
    background: Option<&Color>,
    children: &[ViewNode],
    item: Option<&ItemBindContext>,
    fill_parent: bool,
    allocated_w: f32,
    allocated_h: f32,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let t = rctx.tokens;
    let eff_dir = effective_flow_direction(direction, compact_below, allocated_w);
    let pad = padding.max(0.0);
    let g = gap.max(0.0);
    let inner_w = (allocated_w - pad * 2.0).max(1.0);
    let inner_h = (allocated_h - pad * 2.0).max(1.0);
    let bg = background.map(|c| resolve_view_color(Some(c), t.window_bg, t));
    let has_flex_child = children.iter().any(|c| {
        matches!(
            c,
            ViewNode::Viewport { .. }
                | ViewNode::List { .. }
                | ViewNode::Grid { .. }
                | ViewNode::Pages { .. }
        )
    });

    let mut container = div()
        .id(SharedString::from(format!(
            "wb-flow-{}-{}",
            rctx.workbench_instance_id.0,
            id.unwrap_or("flow")
        )))
        .min_w(px(0.))
        .min_h(px(0.))
        .flex()
        .gap(px(g))
        .p(px(pad));
    // libmpv composites below GPUI. A Flow's background must leave the
    // native viewport transparent. The viewport probe runs in prepaint,
    // so even a resize uses the current frame's bounds, not the last layout.
    if let Some(color) = bg {
        let shell = model.read(cx);
        let page = shell
            .app
            .active_custom_workbench()
            .and_then(|wb| wb.pages.current_page_id());
        let has_video = children.iter().any(|child| {
            super::active_subtree_contains(child, page, &|node| {
                matches!(node, ViewNode::Viewport { .. })
            })
        });
        if has_video {
            let probe = shell.active().probe.clone();
            container = container.relative().child(
                gpui::canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let Some(video) = probe.get().rect else {
                            window.paint_quad(fill(bounds, color));
                            return;
                        };
                        let [x, y, w, h] = video.0.map(|n| px(n as f32));
                        let cutout = Bounds::new(point(x, y), gpui::size(w, h));
                        for tile in background_outside_video(bounds, cutout) {
                            if !tile.is_empty() {
                                window.paint_quad(fill(tile, color));
                            }
                        }
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            );
        } else {
            container = container.bg(color);
        }
    }

    if has_flex_child || fill_parent {
        container = container.flex_1().w_full();
    } else {
        container = container.flex_shrink_0();
    }

    container = match eff_dir {
        FlowDirection::Row => container.flex_row().items_center().flex_wrap(),
        FlowDirection::Column => container.flex_col(),
    };

    // A compact column can be taller than its window. Keep its controls
    // reachable without scrolling a native surface or a virtualized list.
    if !has_flex_child {
        container = container.max_h(px(allocated_h)).overflow_y_scroll();
    }

    let count = children.len().max(1) as f32;
    let child_w = match eff_dir {
        FlowDirection::Row => ((inner_w - g * (count - 1.0)) / count).max(80.0),
        FlowDirection::Column => inner_w,
    };
    let child_h = match eff_dir {
        FlowDirection::Row => inner_h,
        FlowDirection::Column => {
            let available = (inner_h - g * (count - 1.0)).max(1.0);
            // A control row can turn into a tall column at its breakpoint.
            // Bound its height so it can't squeeze the video down to zero.
            if children
                .iter()
                .any(|child| matches!(child, ViewNode::Viewport { .. }))
            {
                available / count
            } else {
                available
            }
        }
    };

    let rendered: Vec<AnyElement> = children
        .iter()
        .map(|child| {
            let cw = match child {
                ViewNode::Canvas { size, .. } => size[0].min(inner_w),
                ViewNode::Grid { .. } | ViewNode::List { .. } | ViewNode::Viewport { .. } => {
                    inner_w
                }
                _ => child_w,
            };
            let ch = match child {
                ViewNode::Canvas { size, .. } => size[1].min(inner_h),
                _ => child_h,
            };
            render_view_node(model, rctx, child, item, false, cw, ch, window, cx)
        })
        .collect();

    container.children(rendered).into_any_element()
}

// Host buttons share keyboard focus and accessible activation, including
// the entry point for configuring a provider from an empty source list.
fn host_button(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    btn_id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    action: impl Fn(&mut WindowShell, &mut Window, &mut Context<WindowShell>) + Clone + 'static,
) -> AnyElement {
    let label = label.into();
    let click = action.clone();
    let weak = model.downgrade();
    div()
        .id(btn_id)
        .h(px(24.))
        .px(px(8.))
        .rounded(t.radius_sm)
        .border_1()
        .border_color(t.line)
        .bg(if enabled { t.panel } else { t.window_bg })
        .text_size(t.text_xs)
        .text_color(if enabled { t.text } else { t.text_faint })
        .flex()
        .items_center()
        .when(enabled, |d| {
            d.cursor_pointer()
                .focusable()
                .tab_stop(true)
                .key_context("WorkbenchButton")
                .focus_visible(|s| s.border_1().border_color(t.accent))
                .hover(|s| s.bg(t.hover))
                .on_click(model_listener(model, move |shell, _, window, cx| {
                    click(shell, window, cx)
                }))
                .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                    let _ = weak.update(cx, |shell, cx| action(shell, window, cx));
                })
        })
        .role(Role::Button)
        .aria_label(label.clone())
        .child(label)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_pages(
    model: &Entity<WindowShell>,
    rctx: &WorkbenchRenderCtx,
    id: Option<&str>,
    start: &str,
    children: &[ViewNode],
    allocated_w: f32,
    allocated_h: f32,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let t = rctx.tokens;
    let (active_page_id, can_back, can_fwd, loc, visit_tabs) = {
        let m = model.read(cx);
        let active_id = m
            .app
            .active_custom_workbench()
            .and_then(|wb| wb.pages.current_page_id())
            .unwrap_or(start)
            .to_owned();
        let wb_back = m
            .app
            .active_custom_workbench()
            .is_some_and(|wb| wb.pages.can_go_back());
        let wb_fwd = m
            .app
            .active_custom_workbench()
            .is_some_and(|wb| wb.pages.can_go_forward());
        let visits = m.app.catalog_visits();
        let active_vid = visits.active_visit_id();
        let tabs: Vec<(u64, String, bool)> = visits
            .ordered_visits()
            .into_iter()
            .map(|v| {
                (
                    v.visit_id,
                    v.tab_label.clone(),
                    Some(v.visit_id) == active_vid,
                )
            })
            .collect();
        (active_id, wb_back, wb_fwd, m.ui_locale(), tabs)
    };

    // Host fallback & navigation bar: ALWAYS present even if a plugin page is empty!
    let host_bar_h = 34.0_f32;
    let mut host_bar = div()
        .id("wb-pages-host-bar")
        .w_full()
        .h(px(host_bar_h))
        .flex_none()
        .px(px(10.))
        .bg(t.panel)
        .border_b_1()
        .border_color(t.line)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            hstack(6.)
                .child(host_button(
                    model,
                    t,
                    "wb-host-back",
                    loc.pick("后退", "Back"),
                    can_back,
                    WindowShell::navigate_workbench_back,
                ))
                .child(host_button(
                    model,
                    t,
                    "wb-host-forward",
                    loc.pick("前进", "Forward"),
                    can_fwd,
                    WindowShell::navigate_workbench_forward,
                ))
                .when(model.read(cx).hidden_playback_page().is_some(), |bar| {
                    bar.child(host_button(
                        model,
                        t,
                        "wb-host-now-playing",
                        loc.pick("播放页", "Now Playing"),
                        true,
                        WindowShell::show_workbench_playback,
                    ))
                }),
        )
        .child(
            hstack(6.)
                .child(host_button(
                    model,
                    t,
                    "wb-host-open-local",
                    loc.pick("打开本地文件", "Open Local File"),
                    true,
                    WindowShell::trigger_workbench_open_local_file,
                ))
                .when(
                    model.read(cx).shell_presentation().titlebar != TitlebarState::Docked,
                    |bar| {
                        bar.child(host_button(
                            model,
                            t,
                            "wb-host-exit-wb",
                            loc.pick("退出工作台", "Exit Workbench"),
                            true,
                            WindowShell::trigger_workbench_exit,
                        ))
                    },
                ),
        );

    if visit_tabs.len() > 1 {
        let tab_strip = hstack(4.)
            .flex_1()
            .min_w(px(0.))
            .overflow_hidden()
            .children(visit_tabs.into_iter().map(|(vid, tab_label, active)| {
                let weak_tab = model.downgrade();
                let weak_a11y = model.downgrade();
                let label_a11y = tab_label.clone();
                div()
                    .id(SharedString::from(format!("wb-visit-tab-{vid}")))
                    .h(px(22.))
                    .px(px(8.))
                    .rounded(t.radius_sm)
                    .bg(if active { t.selected } else { t.window_bg })
                    .border_1()
                    .border_color(if active { t.accent } else { t.line })
                    .text_size(t.text_xs)
                    .text_color(if active { t.text } else { t.text_muted })
                    .cursor_pointer()
                    .focusable()
                    .tab_stop(true)
                    .key_context("WorkbenchButton")
                    .focus_visible(|s| s.border_1().border_color(t.accent))
                    .role(Role::Tab)
                    .aria_label(label_a11y)
                    .aria_selected(active)
                    .on_click(move |_, _, cx| {
                        let _ = weak_tab.update(cx, |shell, cx| {
                            shell.app.catalog_visits_mut().activate_visit(vid);
                            shell.notify_ui(cx);
                        });
                    })
                    .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
                        let _ = weak_a11y.update(cx, |shell, cx| {
                            shell.app.catalog_visits_mut().activate_visit(vid);
                            shell.notify_ui(cx);
                        });
                    })
                    .child(ellipsis_text(tab_label))
            }));
        host_bar = host_bar.child(tab_strip);
    }

    let page_node = children
        .iter()
        .find(|c| c.id() == Some(active_page_id.as_str()))
        .or_else(|| children.iter().find(|c| c.id() == Some(start)))
        .or_else(|| children.first());

    let page_h = (allocated_h - host_bar_h).max(1.0);
    let page_content = match page_node {
        Some(node) => render_view_node(
            model,
            rctx,
            node,
            None,
            true,
            allocated_w,
            page_h,
            window,
            cx,
        ),
        None => render_empty_workbench_fallback(model, t, cx),
    };

    div()
        .id(SharedString::from(format!(
            "wb-pages-{}-{}",
            rctx.workbench_instance_id.0,
            id.unwrap_or("pages")
        )))
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .size_full()
        .flex()
        .flex_col()
        .child(host_bar)
        .child(
            div()
                // Interactive ids are unique only within their own page.
                .id(SharedString::from(format!("wb-page-{active_page_id}")))
                .flex_1()
                .min_w(px(0.))
                .min_h(px(0.))
                .w_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(page_content),
        )
        .into_any_element()
}

/// Host fallback rendered when a custom workbench view or active page is empty.
pub(super) fn render_empty_workbench_fallback(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let loc = model.read(cx).ui_locale();
    div()
        .id("wb-empty-fallback")
        .flex_1()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(12.))
        .bg(t.window_bg)
        .child(
            div()
                .text_size(t.text_md)
                .text_color(t.text_muted)
                .child(loc.pick("当前工作台页面为空", "This workbench page is empty")),
        )
        .child(
            hstack(8.)
                .child(host_button(
                    model,
                    t,
                    "wb-fallback-open-file",
                    loc.pick("打开本地文件", "Open Local File"),
                    true,
                    WindowShell::trigger_workbench_open_local_file,
                ))
                .child(host_button(
                    model,
                    t,
                    "wb-fallback-exit",
                    loc.pick("退出工作台", "Exit Workbench"),
                    true,
                    WindowShell::trigger_workbench_exit,
                )),
        )
        .into_any_element()
}

/// Collects media sources (live + static `source_summaries` for `Dormant` plugins) for `ViewBinding::MediaSources`.
fn collect_media_source_items(shell: &WindowShell) -> Vec<ItemBindContext> {
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();

    let inst_map: std::collections::BTreeMap<&str, String> = shell
        .plugins()
        .list()
        .iter()
        .filter_map(|p| {
            let inst = p
                .binding
                .as_ref()
                .map(|b| b.installed.installation_id.clone())
                .or_else(|| p.installed.as_ref().map(|i| i.installation_id.clone()))?;
            Some((p.id.as_str(), inst))
        })
        .collect();

    for (pid, _pname, src) in shell.plugins().media_sources() {
        let key = (pid.to_owned(), src.id.clone());
        if seen.insert(key) {
            out.push(ItemBindContext {
                item_name: src.name.clone(),
                source_plugin_id: Some(pid.to_owned()),
                source_id: Some(src.id.clone()),
                source_installation_id: inst_map.get(pid).cloned(),
                entry_key: None,
                thumbnail_uri: None,
                is_folder: true,
            });
        }
    }

    for (pid, _pname, summaries) in shell.app.source_summaries() {
        for summary in summaries {
            let key = (pid.to_owned(), summary.entry_id.clone());
            if seen.insert(key) {
                out.push(ItemBindContext {
                    item_name: summary.display_name.clone(),
                    source_plugin_id: Some(pid.to_owned()),
                    source_id: Some(summary.entry_id.clone()),
                    source_installation_id: inst_map.get(pid).cloned(),
                    entry_key: None,
                    thumbnail_uri: None,
                    is_folder: true,
                });
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn render_list(
    model: &Entity<WindowShell>,
    rctx: &WorkbenchRenderCtx,
    id: &str,
    bind: ViewBinding,
    item_tpl: &ViewNode,
    allocated_w: f32,
    allocated_h: f32,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let t = rctx.tokens;
    let (items, loc, list_scroll, visit_footer) = {
        let m = model.read(cx);
        let loc = m.ui_locale();
        let scroll = m.workbench_ui.list_scroll.clone();
        match bind {
            ViewBinding::MediaSources => (collect_media_source_items(m), loc, scroll, None),
            ViewBinding::SourceEntries => {
                let Some(visit) = m.app.catalog_visits().active_visit() else {
                    return div()
                        .id(SharedString::from(format!("wb-list-empty-{id}")))
                        .flex_1()
                        .p(px(16.))
                        .text_size(t.text_sm)
                        .text_color(t.text_muted)
                        .child(loc.pick("暂无目录条目", "No catalog entries"))
                        .into_any_element();
                };
                let entries: Vec<ItemBindContext> = visit
                    .entries
                    .iter()
                    .map(|ve| {
                        let thumb = ve.entry.thumbnail.as_ref().map(|_| MediaUri::Plugin {
                            plugin_id: visit.plugin_id.clone(),
                            source_id: visit.source_id.clone(),
                            entry_id: ve.entry.id.clone(),
                        });
                        ItemBindContext {
                            item_name: ve.entry.name.clone(),
                            source_plugin_id: Some(visit.plugin_id.clone()),
                            source_id: Some(visit.source_id.clone()),
                            source_installation_id: Some(visit.provider_installation_id.clone()),
                            entry_key: Some(ve.key.clone()),
                            thumbnail_uri: thumb,
                            is_folder: ve.entry.kind == SourceEntryKind::Folder,
                        }
                    })
                    .collect();
                let footer = build_visit_footer_state(visit);
                (entries, loc, scroll, footer)
            }
            _ => (Vec::new(), loc, scroll, None),
        }
    };

    let total = items.len();
    let mut rows: Vec<AnyElement> = Vec::with_capacity(total);
    for (idx, it) in items.iter().enumerate() {
        let stable_key = item_stable_key(id, idx, it);
        let rendered_item = render_view_node(
            model,
            rctx,
            item_tpl,
            Some(it),
            true,
            allocated_w,
            40.0,
            window,
            cx,
        );
        rows.push(
            div()
                .id(stable_key)
                .w_full()
                .flex_none()
                .role(Role::ListItem)
                .aria_position_in_set(idx + 1)
                .aria_size_of_set(total)
                .child(rendered_item)
                .into_any_element(),
        );
    }

    let footer_el = visit_footer.map(|st| render_visit_footer(model, st, loc, t));

    div()
        .id(SharedString::from(format!(
            "wb-list-{}-{id}",
            rctx.workbench_instance_id.0
        )))
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .w_full()
        .max_h(px(allocated_h.max(120.0)))
        .overflow_y_scroll()
        .track_scroll(&list_scroll)
        .flex()
        .flex_col()
        .gap(px(6.))
        .role(Role::List)
        .aria_label(id.to_owned())
        .when(rows.is_empty(), |d| {
            if bind == ViewBinding::MediaSources {
                let providers = model.read(cx).plugins().source_providers();
                let prompt = if providers.is_empty() {
                    loc.pick(
                        "请先在设置中启用媒体源插件",
                        "Enable a media source plugin in Settings",
                    )
                } else {
                    loc.pick("还没有媒体源", "No media sources yet")
                };
                return d.child(
                    vstack(10.)
                        .p(px(12.))
                        .text_size(t.text_sm)
                        .text_color(t.text_muted)
                        .child(prompt)
                        .children(providers.into_iter().enumerate().map(|(i, (pid, spec))| {
                            let label = super::super::sidebar::format_add_provider_label(
                                loc,
                                spec.display_short_name(),
                            );
                            let cmd = spec.add_command_id;
                            host_button(
                                model,
                                t,
                                ("wb-provider-add", i),
                                label,
                                true,
                                move |shell, window, cx| {
                                    shell.invoke_plugin_command(&pid, &cmd, window, cx);
                                },
                            )
                        })),
                );
            }
            d.child(
                div()
                    .p(px(12.))
                    .text_size(t.text_sm)
                    .text_color(t.text_muted)
                    .child(loc.pick("暂无内容", "No items")),
            )
        })
        .children(rows)
        .children(footer_el)
        .into_any_element()
}

/// Virtualized `ViewNode::Grid` backed by [`iris_app::CatalogVisitManager`] and
/// [`iris_api::GridMetrics::compute`] (6 cols @ 1140px -> 3 cols @ 564px), stable 3-part
/// provenance keys, bounded stale-cursor `"继续加载"` prompt, and AccessKit list semantics.
#[allow(clippy::too_many_arguments)]
fn render_grid(
    model: &Entity<WindowShell>,
    rctx: &WorkbenchRenderCtx,
    id: &str,
    bind: ViewBinding,
    min_column_width: f32,
    gap: f32,
    prefetch_rows: u8,
    item_tpl: &ViewNode,
    allocated_w: f32,
    allocated_h: f32,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let t = rctx.tokens;
    let safe_gap = if gap.is_finite() && gap >= 0.0 {
        gap
    } else {
        8.0
    };
    let grid_scroll = model.read(cx).workbench_ui.grid_scroll.clone();
    let scroll_y = (-f32::from(grid_scroll.offset().y)).max(0.0);

    // Estimate poster card row height from item aspect (e.g. 2:3 + label) so row virtualization matches layout.
    let probe_metrics =
        iris_api::GridMetrics::compute(allocated_w, min_column_width, safe_gap, 1, prefetch_rows);
    let col_w = probe_metrics.column_width.max(48.0);
    let aspect_ratio = extract_item_image_aspect(item_tpl).unwrap_or(1.5);
    let card_h = (col_w * aspect_ratio + 34.0).clamp(96.0, 460.0);
    let row_stride = (card_h + safe_gap).max(1.0);
    let visible_rows = ((allocated_h / row_stride).ceil() as u32).clamp(1, 32);
    let requested_first_row = (scroll_y / row_stride).floor().max(0.0) as u32;

    let (
        columns,
        column_width,
        total_items,
        start_idx,
        visible_items,
        selected_key,
        visit_footer,
        loc,
    ) = {
        let m = model.read(cx);
        let loc = m.ui_locale();
        if bind != ViewBinding::SourceEntries {
            let sources = collect_media_source_items(m);
            let total = sources.len();
            let metrics = iris_api::GridMetrics::compute(
                allocated_w,
                min_column_width,
                safe_gap,
                visible_rows,
                prefetch_rows,
            );
            let (s, e) = metrics.visible_item_range(requested_first_row, total);
            (
                metrics.columns.max(1) as usize,
                metrics.column_width,
                total,
                s,
                sources[s..e].to_vec(),
                None,
                None,
                loc,
            )
        } else {
            let Some(visit) = m.app.catalog_visits().active_visit() else {
                return div()
                    .id(SharedString::from(format!("wb-grid-empty-{id}")))
                    .flex_1()
                    .p(px(16.))
                    .text_size(t.text_sm)
                    .text_color(t.text_muted)
                    .child(loc.pick("正在加载目录或暂无条目…", "Loading catalog or no items…"))
                    .into_any_element();
            };
            let cur_cols = probe_metrics.columns.max(1) as usize;
            let prev_cols = m.workbench_ui.last_grid_columns.replace(Some(cur_cols));
            let reflow_keep_focus = prev_cols.is_some_and(|prev| prev != cur_cols);
            let grid_win = visit.compute_grid_window(
                allocated_w,
                min_column_width,
                safe_gap,
                visible_rows,
                prefetch_rows,
                requested_first_row,
                reflow_keep_focus,
            );
            if reflow_keep_focus && grid_win.first_visible_row != requested_first_row {
                let target_y = -(grid_win.first_visible_row as f32 * row_stride);
                grid_scroll.set_offset(gpui::point(px(0.), px(target_y)));
            }
            let (s, e) = grid_win.visible_range;
            let slice: Vec<ItemBindContext> = visit.entries[s..e]
                .iter()
                .map(|ve| {
                    let thumb = ve.entry.thumbnail.as_ref().map(|_| MediaUri::Plugin {
                        plugin_id: visit.plugin_id.clone(),
                        source_id: visit.source_id.clone(),
                        entry_id: ve.entry.id.clone(),
                    });
                    ItemBindContext {
                        item_name: ve.entry.name.clone(),
                        source_plugin_id: Some(visit.plugin_id.clone()),
                        source_id: Some(visit.source_id.clone()),
                        source_installation_id: Some(visit.provider_installation_id.clone()),
                        entry_key: Some(ve.key.clone()),
                        thumbnail_uri: thumb,
                        is_folder: ve.entry.kind == SourceEntryKind::Folder,
                    }
                })
                .collect();
            (
                grid_win.metrics.columns.max(1) as usize,
                grid_win.metrics.column_width,
                visit.entries.len(),
                s,
                slice,
                visit.selected_entry_id.clone(),
                build_visit_footer_state(visit),
                loc,
            )
        }
    };

    // Virtualization top & bottom spacers so GPUI only mounts `visible_range` cards.
    let start_row = start_idx / columns;
    let total_rows = if total_items == 0 {
        0
    } else {
        total_items.div_ceil(columns)
    };
    let rendered_end_idx = start_idx + visible_items.len();
    let rendered_end_row = if rendered_end_idx == 0 {
        0
    } else {
        rendered_end_idx.div_ceil(columns)
    };
    let top_spacer_h = (start_row as f32) * row_stride;
    let bottom_spacer_h = (total_rows.saturating_sub(rendered_end_row) as f32) * row_stride;

    // Group materialized slice into rows of `columns` width.
    let mut row_elements: Vec<AnyElement> = Vec::new();
    for (chunk_idx, chunk) in visible_items.chunks(columns).enumerate() {
        let mut cells: Vec<AnyElement> = Vec::with_capacity(chunk.len());
        for (col_idx, it) in chunk.iter().enumerate() {
            let abs_idx = start_idx + chunk_idx * columns + col_idx;
            let stable_key = item_stable_key(id, abs_idx, it);
            let is_selected = selected_key.is_some() && it.entry_key == selected_key;
            let card = render_view_node(
                model,
                rctx,
                item_tpl,
                Some(it),
                true,
                column_width,
                card_h,
                window,
                cx,
            );
            cells.push(
                div()
                    .id(stable_key)
                    .w(px(column_width))
                    .flex_none()
                    .role(Role::ListItem)
                    .aria_position_in_set(abs_idx + 1)
                    .aria_size_of_set(total_items)
                    .aria_selected(is_selected)
                    .child(card)
                    .into_any_element(),
            );
        }
        row_elements.push(
            div()
                .w_full()
                .flex_none()
                .flex()
                .flex_row()
                .gap(px(safe_gap))
                .children(cells)
                .into_any_element(),
        );
    }

    let footer_el = visit_footer.map(|st| render_visit_footer(model, st, loc, t));

    div()
        .id(SharedString::from(format!(
            "wb-grid-{}-{id}",
            rctx.workbench_instance_id.0
        )))
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .w_full()
        .max_h(px(allocated_h.max(120.0)))
        .overflow_y_scroll()
        .track_scroll(&grid_scroll)
        .flex()
        .flex_col()
        .gap(px(safe_gap))
        .role(Role::List)
        .aria_label(id.to_owned())
        .when(top_spacer_h > 0.5, |d| {
            d.child(div().w_full().flex_none().h(px(top_spacer_h)))
        })
        .children(row_elements)
        .when(bottom_spacer_h > 0.5, |d| {
            d.child(div().w_full().flex_none().h(px(bottom_spacer_h)))
        })
        .children(footer_el)
        .into_any_element()
}

struct VisitFooterState {
    visit_id: u64,
    plugin_id: String,
    source_id: String,
    folder_id: Option<String>,
    next_cursor: Option<String>,
    show_load_more: bool,
    error: Option<CatalogPaginationError>,
}

fn build_visit_footer_state(visit: &iris_app::CatalogVisit) -> Option<VisitFooterState> {
    let show_load_more =
        visit.should_show_load_more_prompt() || (!visit.exhausted && visit.next_cursor.is_some());
    if !show_load_more && visit.error.is_none() {
        return None;
    }
    Some(VisitFooterState {
        visit_id: visit.visit_id,
        plugin_id: visit.plugin_id.clone(),
        source_id: visit.source_id.clone(),
        folder_id: visit.folder_id.clone(),
        next_cursor: visit.next_cursor.clone(),
        show_load_more,
        error: visit.error.clone(),
    })
}

fn render_visit_footer(
    model: &Entity<WindowShell>,
    st: VisitFooterState,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    let mut wrap = div()
        .w_full()
        .flex_none()
        .py(px(10.))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(8.));

    if let Some(err) = st.error {
        let msg = match err {
            CatalogPaginationError::NonAdvancingCursor { .. } => loc.pick(
                "分页游标未推进，已停止自动翻页",
                "Pagination cursor did not advance; stopped auto-fetching",
            ),
            CatalogPaginationError::DuplicateCursor { .. } => loc.pick(
                "检测到重复分页游标，已停止翻页",
                "Duplicate pagination cursor detected; stopped paging",
            ),
            CatalogPaginationError::SourceFailed(ref detail) if !detail.trim().is_empty() => {
                detail.as_str()
            }
            CatalogPaginationError::SourceFailed(_) => {
                loc.pick("加载目录失败", "Failed to load catalog")
            }
        }
        .to_owned();
        let weak_retry = model.downgrade();
        let vid = st.visit_id;
        let pid = st.plugin_id.clone();
        let sid = st.source_id.clone();
        let fid = st.folder_id.clone();
        wrap = wrap
            .child(div().text_size(t.text_xs).text_color(t.danger).child(msg))
            .child(
                div()
                    .id(SharedString::from(format!("wb-visit-retry-{vid}")))
                    .px(px(10.))
                    .py(px(4.))
                    .rounded(t.radius_sm)
                    .bg(t.panel)
                    .border_1()
                    .border_color(t.line)
                    .text_size(t.text_xs)
                    .text_color(t.text)
                    .cursor_pointer()
                    .focusable()
                    .tab_stop(true)
                    .key_context("WorkbenchButton")
                    .focus_visible(|s| s.border_1().border_color(t.accent))
                    .role(Role::Button)
                    .aria_label(loc.pick("重试", "Retry"))
                    .on_click(move |_, _, cx| {
                        let _ = weak_retry.update(cx, |shell, cx| {
                            shell.app.catalog_visits_mut().retry_visit(vid);
                            shell.browse_plugin_source(&pid, &sid, fid.clone(), None, None, cx);
                        });
                    })
                    .child(loc.pick("重试", "Retry")),
            );
    } else if st.show_load_more
        && let Some(cursor) = st.next_cursor
    {
        let label = loc.pick("继续加载", "Load More");
        let weak_more = model.downgrade();
        let weak_a11y = model.downgrade();
        let pid = st.plugin_id;
        let sid = st.source_id;
        let fid = st.folder_id;
        let pid2 = pid.clone();
        let sid2 = sid.clone();
        let fid2 = fid.clone();
        let cur2 = cursor.clone();
        wrap = wrap.child(
            div()
                .id(SharedString::from(format!(
                    "wb-visit-load-more-{}",
                    st.visit_id
                )))
                .px(px(14.))
                .py(px(6.))
                .rounded(t.radius_sm)
                .bg(t.panel)
                .border_1()
                .border_color(t.line_strong)
                .hover(|s| s.bg(t.hover))
                .text_size(t.text_sm)
                .text_color(t.text)
                .cursor_pointer()
                .focusable()
                .tab_stop(true)
                .key_context("WorkbenchButton")
                .focus_visible(|s| s.border_1().border_color(t.accent))
                .role(Role::Button)
                .aria_label(label)
                .on_click(move |_, _, cx| {
                    let _ = weak_more.update(cx, |shell, cx| {
                        shell.browse_plugin_source(
                            &pid,
                            &sid,
                            fid.clone(),
                            Some(cursor.clone()),
                            None,
                            cx,
                        );
                    });
                })
                .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
                    let _ = weak_a11y.update(cx, |shell, cx| {
                        shell.browse_plugin_source(
                            &pid2,
                            &sid2,
                            fid2.clone(),
                            Some(cur2.clone()),
                            None,
                            cx,
                        );
                    });
                })
                .child(label),
        );
    }
    wrap.into_any_element()
}

fn item_stable_key(container_id: &str, idx: usize, it: &ItemBindContext) -> SharedString {
    if let Some(key) = it.entry_key.as_ref() {
        SharedString::from(format!(
            "wb-entry-{container_id}-{}:{}:{}",
            key.provider_installation_id, key.source_id, key.entry_id
        ))
    } else if let (Some(pid), Some(sid)) = (it.source_plugin_id.as_deref(), it.source_id.as_deref())
    {
        let installation = it.source_installation_id.as_deref().unwrap_or("");
        SharedString::from(format!("wb-src-{container_id}-{installation}:{pid}:{sid}"))
    } else {
        SharedString::from(format!("wb-item-{container_id}-{idx}"))
    }
}

fn extract_item_image_aspect(node: &ViewNode) -> Option<f32> {
    match node {
        ViewNode::Button {
            image:
                Some(ImageBindSpec {
                    aspect: Some([aw, ah]),
                    ..
                }),
            ..
        } if *aw > 0 && *ah > 0 => Some((*ah as f32) / (*aw as f32)),
        ViewNode::Flow { children, .. } => children.iter().find_map(extract_item_image_aspect),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn render_flow_button(
    model: &Entity<WindowShell>,
    rctx: &WorkbenchRenderCtx,
    node_id: &str,
    action: ViewAction,
    target: Option<&str>,
    label: Option<&TextSpec>,
    image: Option<&ImageBindSpec>,
    shape: Option<&ButtonShape>,
    fill: Option<&Color>,
    foreground: Option<&Color>,
    icon: Option<&str>,
    item: Option<&ItemBindContext>,
    allocated_w: f32,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let t = rctx.tokens;
    let wb_id = rctx.workbench_instance_id;
    let (label_text, icon_uri, disabled, thumb_img, need_thumb_fetch) = {
        let shell = model.read(cx);
        let text = label
            .map(|spec| resolve_localized_text(shell, rctx, spec, item, None))
            .unwrap_or_default();
        let ic = icon.and_then(|ic| resolve_button_icon_uri(shell, rctx, ic, action));
        let is_disabled = match action {
            ViewAction::EntryActions => shell.entry_menu(item).is_none(),
            ViewAction::TranslateTrack => {
                shell.app.subtitle_translators().is_empty()
                    || shell.app.readable_subtitle_tracks().is_empty()
            }
            ViewAction::NavigateBack => !shell
                .app
                .active_custom_workbench()
                .is_some_and(|wb| wb.pages.can_go_back()),
            _ => false,
        };
        let (thumb, need_fetch) = if image.is_some()
            && let Some(uri) = item.and_then(|it| it.thumbnail_uri.as_ref())
        {
            if let Some(cached) = shell.cached_plugin_thumbnail(uri) {
                (Some(cached), None)
            } else if shell.needs_plugin_thumbnail(uri) {
                (None, Some(uri.clone()))
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };
        (text, ic, is_disabled, thumb, need_fetch)
    };

    if let Some(uri) = need_thumb_fetch {
        let weak = model.downgrade();
        window.on_next_frame(move |_, cx| {
            let _ = weak.update(cx, |shell, cx| {
                shell.request_plugin_thumbnails(vec![uri], cx);
            });
        });
    }

    let aria_label = if !label_text.trim().is_empty() {
        label_text.clone()
    } else {
        node_id.to_owned()
    };
    let bg = if disabled {
        t.window_bg
    } else {
        resolve_view_color(fill, t.panel, t)
    };
    let fg = if disabled {
        t.text_faint
    } else {
        resolve_view_color(foreground, t.text, t)
    };

    let item_key_suffix = item
        .and_then(|it| it.entry_key.as_ref())
        .map(|k| {
            format!(
                "-{}:{}:{}",
                k.provider_installation_id, k.source_id, k.entry_id
            )
        })
        .or_else(|| {
            item.and_then(|it| it.source_id.as_deref())
                .map(|sid| format!("-{sid}"))
        })
        .unwrap_or_default();
    let elem_id = SharedString::from(format!("wb-btn-{}-{node_id}{item_key_suffix}", wb_id.0));

    let id_down = node_id.to_owned();
    let id_up = node_id.to_owned();
    let target_down = target.map(str::to_owned);
    let target_up = target.map(str::to_owned);
    let target_key = target.map(str::to_owned);
    let target_a11y = target.map(str::to_owned);
    let item_down = item.cloned();
    let item_up = item.cloned();
    let item_key = item.cloned();
    let item_a11y = item.cloned();
    let weak_a11y = model.downgrade();

    let mut btn = div()
        .id(elem_id)
        .border_1()
        .border_color(if fill.is_some() { bg } else { t.line })
        .bg(bg)
        .text_color(fg)
        .role(Role::Button)
        .aria_label(aria_label);

    match shape {
        Some(ButtonShape::Rect {
            width,
            height,
            radius,
        }) => {
            btn = btn
                .w(px(*width))
                .h(px(*height))
                .rounded(px(radius.unwrap_or(4.0)));
        }
        Some(ButtonShape::Circle { radius, .. }) => {
            btn = btn.w(px(*radius * 2.0)).h(px(*radius * 2.0)).rounded_full();
        }
        None => {
            btn = btn.rounded(t.radius_sm);
        }
    }

    if image.is_some() {
        let aspect = image
            .and_then(|i| i.aspect)
            .filter(|[w, h]| *w > 0 && *h > 0)
            .map_or(1.5, |[w, h]| (h as f32) / (w as f32));
        let poster_w = allocated_w.clamp(64.0, 360.0);
        let poster_h = (poster_w * aspect).clamp(64.0, 380.0);
        btn = btn
            .w_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .h(px(poster_h))
                    .bg(t.window_bg)
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(thumb_img.is_none(), |d| {
                        let glyph = if item.is_some_and(|it| it.is_folder) {
                            Icon::Folder
                        } else {
                            Icon::Video
                        };
                        d.child(kit_icon(glyph, IconSize::Lg, t.text_dim, t))
                    })
                    .when_some(thumb_img, |d, image| {
                        d.child(img(image).size_full().object_fit(ObjectFit::Cover))
                    }),
            )
            .when(!label_text.is_empty(), |d| {
                d.child(
                    div()
                        .w_full()
                        .px(px(8.))
                        .py(px(6.))
                        .text_size(t.text_sm)
                        .text_color(fg)
                        .child(ellipsis_text(label_text.clone())),
                )
            });
    } else {
        btn = btn
            .px(px(12.))
            .py(px(6.))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .when_some(icon_uri, |d, uri| {
                d.child(svg().path(uri).size(px(15.)).flex_none().text_color(fg))
            })
            .when(!label_text.is_empty(), |d| {
                d.child(div().text_size(t.text_sm).text_color(fg).child(label_text))
            });
    }

    if !disabled {
        btn = btn
            .cursor_pointer()
            .focusable()
            .tab_stop(true)
            .key_context("WorkbenchButton")
            .focus_visible(|s| s.border_1().border_color(t.accent))
            .hover(|s| s.opacity(0.9))
            .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                let target_ref = target_a11y.as_deref();
                let item_ref = item_a11y.as_ref();
                let _ = weak_a11y.update(cx, |shell, cx| {
                    shell.execute_workbench_action(wb_id, action, target_ref, item_ref, window, cx);
                });
            })
            .on_mouse_down(
                MouseButton::Left,
                model_listener(model, move |shell, _: &MouseDownEvent, _, _| {
                    if shell.has_active_modal() {
                        return;
                    }
                    let meaning = compute_button_meaning(
                        shell,
                        &id_down,
                        action,
                        target_down.as_deref(),
                        item_down.as_ref(),
                    );
                    if let Some(wb) = shell.app.active_custom_workbench_mut()
                        && wb.workbench_instance_id == wb_id
                    {
                        wb.button.press(meaning);
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                model_listener(model, move |shell, _: &MouseUpEvent, window, cx| {
                    let current = compute_button_meaning(
                        shell,
                        &id_up,
                        action,
                        target_up.as_deref(),
                        item_up.as_ref(),
                    );
                    let outcome = shell
                        .app
                        .active_custom_workbench_mut()
                        .filter(|wb| wb.workbench_instance_id == wb_id)
                        .map(|wb| wb.button.release(&current, true))
                        .unwrap_or(ButtonReleaseOutcome::Idle);
                    if let ButtonReleaseOutcome::Execute(meaning) = outcome {
                        cx.stop_propagation();
                        shell.execute_workbench_action(
                            wb_id,
                            meaning.action,
                            meaning.target.as_deref(),
                            item_up.as_ref(),
                            window,
                            cx,
                        );
                    }
                }),
            )
            .on_key_down(model_listener(
                model,
                move |shell, ev: &KeyDownEvent, window, cx| {
                    if shell.has_active_modal() {
                        return;
                    }
                    let mods = ev.keystroke.modifiers;
                    if mods.alt || mods.control || mods.platform {
                        return;
                    }
                    if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                        cx.stop_propagation();
                        shell.execute_workbench_action(
                            wb_id,
                            action,
                            target_key.as_deref(),
                            item_key.as_ref(),
                            window,
                            cx,
                        );
                    }
                },
            ));
    }

    btn.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_text_node(
    model: &Entity<WindowShell>,
    rctx: &WorkbenchRenderCtx,
    id: Option<&str>,
    bind: Option<ViewBinding>,
    value: Option<&str>,
    message_key: Option<&str>,
    format: Option<TextFormat>,
    foreground: Option<&Color>,
    font_size: Option<f32>,
    item: Option<&ItemBindContext>,
    cx: &App,
) -> AnyElement {
    let t = rctx.tokens;
    let shell = model.read(cx);
    let spec = TextSpec {
        bind,
        value: value.map(str::to_owned),
        message_key: message_key.map(str::to_owned),
    };
    let text = resolve_localized_text(shell, rctx, &spec, item, format);
    let fg = resolve_view_color(foreground, t.text, t);
    let sz = font_size.unwrap_or(14.0);
    let mut el = div()
        .id(SharedString::from(format!(
            "wb-text-{}-{}",
            rctx.workbench_instance_id.0,
            id.unwrap_or("t")
        )))
        .min_w(px(0.))
        .text_size(px(sz))
        .text_color(fg);
    if matches!(
        format,
        Some(TextFormat::Time | TextFormat::Speed | TextFormat::Percent)
    ) {
        el = el.font_family(ThemeFonts::of(cx).mono);
    }
    el.child(text).into_any_element()
}

/// Renders matching consenting plugin component slots (e.g. `accept: "media.tools"`)
/// with isolated pointer input and clean focus return if the plugin is removed.
#[allow(clippy::too_many_arguments)]
fn render_slot(
    model: &Entity<WindowShell>,
    rctx: &WorkbenchRenderCtx,
    id: &str,
    accept: &str,
    allocated_w: f32,
    allocated_h: f32,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    if rctx.in_slot {
        return div()
            .id(SharedString::from(format!("wb-slot-nested-{id}")))
            .into_any_element();
    }
    let matching: Vec<(
        String,
        String,
        String,
        Arc<iris_plugin_host::ValidatedWorkbenchBundle>,
    )> = {
        let shell = model.read(cx);
        shell
            .app
            .component_slots(Some(accept))
            .into_iter()
            .filter_map(|(pid, spec, bundle)| {
                let digest_hex = shell
                    .plugins()
                    .list()
                    .iter()
                    .find(|p| p.id == pid)
                    .and_then(|info| info.installed.as_ref())
                    .map(|inst| crate::assets::format_digest_hex(&inst.digest))?;
                Some((pid.to_owned(), spec.id.clone(), digest_hex, bundle))
            })
            .collect()
    };
    if matching.is_empty() {
        return div()
            .id(SharedString::from(format!("wb-slot-empty-{id}")))
            .into_any_element();
    }
    let mut slot_children = Vec::new();
    for (slot_pid, slot_view_id, slot_digest_hex, slot_bundle) in matching {
        let Some(doc) = slot_bundle.component_slot_views.get(&slot_view_id).cloned() else {
            continue;
        };
        let Some(slot_ctx) = rctx.enter_slot(slot_pid.clone(), slot_digest_hex, slot_bundle) else {
            continue;
        };
        let node_el = render_view_node(
            model,
            &slot_ctx,
            &doc.root,
            None,
            true,
            allocated_w,
            allocated_h,
            window,
            cx,
        );
        slot_children.push(
            div()
                .id(SharedString::from(format!(
                    "wb-slot-{id}-{slot_pid}-{slot_view_id}"
                )))
                .flex()
                .items_center()
                .gap(px(6.))
                // Isolate slot pointer interaction from background viewport/player handlers.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(node_el)
                .into_any_element(),
        );
    }

    div()
        .id(SharedString::from(format!("wb-slot-{id}")))
        .flex()
        .items_center()
        .gap(px(6.))
        .children(slot_children)
        .into_any_element()
}

/// Renders all host-trusted custom workbench consent & stream-guard modals using
/// built-in `"graphite"` tokens strictly (NEVER the active plugin theme!).
pub(in crate::ui) fn render_trusted_workbench_modals(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &App,
) -> Vec<AnyElement> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    // Security invariant: trusted host consent modals ALWAYS use built-in "graphite".
    let t = ThemeTokens::resolve_scaled("graphite", None, m.settings().ui_size);
    let mono_font = ThemeFonts::of(cx).mono;
    let vp = window.viewport_size();
    let scrim_top = f32::from(m.modal_scrim_top(ThemeTokens::of(cx)));
    let modal_w = (f32::from(vp.width) - 24.).clamp(0., 600.);
    let modal_max_h = (f32::from(vp.height) - scrim_top - 24.).clamp(0., 580.);
    let mut modals = Vec::new();

    if let Some((preset_id, affected_plugins)) = m.pending_preset_stream_guard.as_ref() {
        use super::super::strings::presets as p_str;
        let preset_name = m
            .app
            .find_preset(preset_id)
            .map(|p| p_str::preset_display_name(loc, &p))
            .unwrap_or_else(|| preset_id.clone());
        let affected_names: Vec<String> = affected_plugins
            .iter()
            .map(|pid| {
                let name = m.plugins().display_name(pid);
                if name == *pid {
                    pid.clone()
                } else {
                    format!("{name} ({pid})")
                }
            })
            .collect();
        let mut body =
            vstack(10.)
                .w_full()
                .min_w(px(0.))
                .child(div().text_size(t.text_md).text_color(t.text).child(
                    p_str::stream_guard_desc(loc, &preset_name, affected_names.len()),
                ))
                .child(section_label(p_str::stream_guard_plugins_heading(loc), t));
        let mut list_card = surface_card(6., t).min_w(px(0.)).border_color(t.danger);
        for item in affected_names {
            list_card = list_card.child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text)
                    .child(format!("• {item}")),
            );
        }
        body =
            body.child(list_card)
                .child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .child(loc.pick(
                            "取消将保持当前窗口与其他窗口的流媒体播放不受影响。",
                            "Cancelling keeps all active streams untouched across every window.",
                        )),
                );
        let cancel: ModalCallback<WindowShell> =
            Rc::new(|this, window, cx| this.cancel_preset_stream_guard(window, cx));
        let confirm: ModalCallback<WindowShell> =
            Rc::new(|this, window, cx| this.confirm_preset_stream_guard(window, cx));
        modals.push(modal_shell(
            model,
            ModalShellSpec::dialog(
                "host-preset-stream-guard",
                p_str::stream_guard_title(loc),
                modal_w,
                modal_max_h,
                p_str::stream_guard_cancel_btn(loc),
                p_str::stream_guard_confirm_btn(loc),
                body.into_any_element(),
                cancel,
                confirm,
            )
            .with_submit_danger(true),
            t,
            cx,
        ));
    }

    if let Some(prompt) = m.pending_workbench_consent.as_ref() {
        let digest_chunks = format_digest_chunks(&prompt.content_digest);
        let identity_card = surface_card(8., t)
            .min_w(px(0.))
            .child(meta_line(
                loc.pick("工作台插件", "Workbench Plugin"),
                format!("{} ({})", prompt.plugin_name, prompt.plugin_id),
                false,
                t,
                &mono_font,
            ))
            .child(meta_line(
                loc.pick("执行模式", "Execution Mode"),
                if prompt.has_wasm_code {
                    loc.pick(
                        "声明式布局 + 沙箱 Wasm",
                        "Declarative View + Sandboxed Wasm",
                    )
                    .to_owned()
                } else {
                    loc.pick(
                        "纯声明式工作台（零 Wasm）",
                        "Pure Declarative Workbench (Zero Wasm)",
                    )
                    .to_owned()
                },
                false,
                t,
                &mono_font,
            ))
            .child(meta_line(
                loc.pick("包摘要 (SHA-256)", "Package Digest (SHA-256)"),
                digest_chunks,
                true,
                t,
                &mono_font,
            ));

        let mut scope_box = vstack(4.).w_full().min_w(px(0.)).child(section_label(
            loc.pick(
                "宿主派生的直接操作范围",
                "Host-Derived Direct Operation Scope",
            ),
            t,
        ));
        for line in &prompt.capabilities_lines {
            scope_box = scope_box.child(
                div()
                    .text_size(t.text_md)
                    .text_color(t.text)
                    .child(format!("• {line}")),
            );
        }

        let mut bounds_box = vstack(4.)
            .w_full()
            .min_w(px(0.))
            .pt(px(6.))
            .border_t_1()
            .border_color(t.line)
            .child(section_label(
                loc.pick("宿主安全边界保证", "Host Security Guarantees"),
                t,
            ));
        for line in &prompt.boundary_guarantees {
            bounds_box = bounds_box.child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(format!("✓ {line}")),
            );
        }

        let body = vstack(10.)
            .w_full()
            .min_w(px(0.))
            .child(identity_card)
            .child(
                div()
                    .text_size(t.text_md)
                    .text_color(t.text)
                    .child(prompt.summary.clone()),
            )
            .child(scope_box)
            .child(bounds_box);

        let cancel: ModalCallback<WindowShell> =
            Rc::new(|this, window, cx| this.cancel_custom_workbench_consent(window, cx));
        let confirm: ModalCallback<WindowShell> =
            Rc::new(|this, window, cx| this.confirm_custom_workbench_consent(window, cx));
        modals.push(modal_shell(
            model,
            ModalShellSpec::dialog(
                "host-workbench-consent",
                prompt.title.clone(),
                modal_w,
                modal_max_h,
                super::super::strings::settings::workspace::workbench_consent_cancel_btn(loc),
                super::super::strings::settings::workspace::workbench_consent_confirm_btn(loc),
                body.into_any_element(),
                cancel,
                confirm,
            ),
            t,
            cx,
        ));
    }

    if let Some(menu) = m.workbench_ui.entry_menu.as_ref() {
        let mut body = vstack(8.).w_full().child(
            div()
                .text_color(t.text_dim)
                .child(format!("{} · {}", menu.name, menu.plugin_id)),
        );
        for (i, action) in menu.choices.iter().enumerate() {
            let choice = action.clone();
            body = body.child(
                chip_button(
                    ("entry-choice", i),
                    action.label.clone(),
                    menu.selected == Some(i),
                    t,
                )
                .on_click(model_listener(model, move |this, _, _, cx| {
                    if let Some(menu) = this.workbench_ui.entry_menu.as_mut()
                        && menu.choices.get(i) == Some(&choice)
                    {
                        menu.selected = Some(i);
                        this.notify_ui(cx);
                    }
                })),
            );
        }
        modals.push(modal_shell(
            model,
            ModalShellSpec::dialog(
                "host-entry-menu",
                loc.pick("选择条目操作", "Choose an entry action"),
                modal_w,
                modal_max_h,
                loc.pick("取消", "Cancel"),
                loc.pick("执行所选操作", "Run selected action"),
                body.into_any_element(),
                Rc::new(|this: &mut WindowShell, window, cx| this.close_entry_menu(window, cx)),
                Rc::new(|this, window, cx| this.confirm_entry_menu(window, cx)),
            )
            .with_submit_busy(menu.selected.is_none()),
            t,
            cx,
        ));
    }

    if let Some(sub) = m.pending_subtitle_transfer.as_ref() {
        let mut body = vstack(10.)
            .w_full()
            .min_w(px(0.))
            .child(meta_line(
                loc.pick("完整字幕轨道", "Full subtitle track"),
                format!(
                    "{} (#{}, rev {})",
                    sub.track_label, sub.track.id, sub.track_revision
                ),
                false,
                t,
                &mono_font,
            ))
            .child(section_label(
                loc.pick(
                    "选择翻译提供者和目的地",
                    "Choose a translator and destination",
                ),
                t,
            ));
        for (i, route) in sub.routes.iter().enumerate() {
            let selected = sub.selected == Some(i);
            let expected = route.clone();
            let destination = route
                .destination
                .clone()
                .unwrap_or_else(|| loc.pick("仅本地", "Local only").to_owned());
            let label = format!("{} ({})", route.name, route.plugin_id);
            body = body.child(
                surface_card(5., t)
                    .min_w(px(0.))
                    .child(chip_button(("translator", i), label, selected, t).on_click(
                        model_listener(model, move |this, _, _, cx| {
                            if let Some(prompt) = this.pending_subtitle_transfer.as_mut()
                                && prompt.routes.get(i) == Some(&expected)
                            {
                                prompt.selected = Some(i);
                                this.notify_ui(cx);
                            }
                        }),
                    ))
                    .child(
                        div()
                            .text_size(t.text_sm)
                            .text_color(t.text)
                            .child(destination),
                    ),
            );
        }
        let mut languages = hstack(5.).flex_wrap().w_full();
        for (code, label) in [
            ("zh-Hans", "简体中文"),
            ("zh-Hant", "繁體中文"),
            ("en", "English"),
            ("ja", "日本語"),
            ("ko", "한국어"),
            ("fr", "Français"),
            ("de", "Deutsch"),
            ("es", "Español"),
            ("pt", "Português"),
            ("it", "Italiano"),
            ("ru", "Русский"),
            ("ar", "العربية"),
            ("hi", "हिन्दी"),
            ("id", "Bahasa Indonesia"),
            ("vi", "Tiếng Việt"),
        ] {
            languages = languages.child(
                chip_button(
                    SharedString::from(format!("translate-{code}")),
                    label,
                    sub.target_lang == Some(code),
                    t,
                )
                .on_click(model_listener(model, move |this, _, _, cx| {
                    if let Some(prompt) = this.pending_subtitle_transfer.as_mut() {
                        prompt.target_lang = Some(code);
                        this.notify_ui(cx);
                    }
                })),
            );
        }
        body = body
            .child(section_label(
                loc.pick("选择目标语言", "Choose a target language"),
                t,
            ))
            .child(languages);
        if let Some(route) = sub.route() {
            let explanation = match route.mode {
                SubtitleTransferMode::LocalOnly => loc.pick(
                    "字幕仅交给所选本地插件翻译，不联网。",
                    "Only the selected local translator receives the text. No network transfer.",
                ),
                SubtitleTransferMode::HostMediated => loc.pick(
                    "Iris 仅向以下 HTTPS 地址提交一次字幕文本。",
                    "Iris sends the subtitle text once to this HTTPS address.",
                ),
            };
            let mut summary = surface_card(7., t)
                .min_w(px(0.))
                .border_color(t.accent)
                .child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text)
                        .child(explanation),
                );
            if let Some(endpoint) = &route.destination {
                summary = summary.child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text)
                        .child(endpoint.clone()),
                );
            }
            summary = summary
                .child(meta_line(
                    loc.pick("接收方与目标语言", "Recipient and language"),
                    format!("{} · {}", route.plugin_id, sub.target_lang.unwrap_or("—")),
                    false,
                    t,
                    &mono_font,
                ))
                .child(meta_line(
                    loc.pick("大小上限和有效期", "Size limit and lifetime"),
                    format!(
                        "{} bytes · {} s",
                        route.max_bytes,
                        iris_plugin_host::SUBTITLE_GRANT_TTL.as_secs()
                    ),
                    false,
                    t,
                    &mono_font,
                ));
            if let Some(note) = &route.disclosure {
                summary = summary.child(meta_line(
                    loc.pick("插件声明", "Plugin disclosure"),
                    note.clone(),
                    false,
                    t,
                    &mono_font,
                ));
            }
            body = body.child(summary);
        }

        let cancel: ModalCallback<WindowShell> =
            Rc::new(|this, window, cx| this.cancel_subtitle_transfer_prompt(window, cx));
        let confirm: ModalCallback<WindowShell> =
            Rc::new(|this, window, cx| this.confirm_subtitle_transfer_prompt(window, cx));
        modals.push(modal_shell(
            model,
            ModalShellSpec::dialog(
                "host-subtitle-transfer-consent",
                super::super::strings::settings::workspace::subtitle_transfer_consent_title(loc),
                modal_w,
                modal_max_h,
                super::super::strings::settings::workspace::subtitle_transfer_cancel_btn(loc),
                super::super::strings::settings::workspace::subtitle_transfer_confirm_btn(loc),
                body.into_any_element(),
                cancel,
                confirm,
            )
            .with_submit_busy(!sub.can_submit()),
            t,
            cx,
        ));
    }

    if let Some((conflict_key, active_owner, challenger)) = m.pending_automation_conflict.clone() {
        let notice = iris_app::i18n::automation_conflict_notice(
            loc,
            conflict_key,
            &active_owner,
            &challenger,
        );
        let active_label = format!("{} / {}", active_owner.plugin_id, active_owner.rule_id);
        let challenger_label = format!("{} / {}", challenger.plugin_id, challenger.rule_id);
        let body = vstack(8.)
            .w_full()
            .min_w(px(0.))
            .child(div().text_size(t.text_md).text_color(t.text).child(notice))
            .child(
                surface_card(6., t)
                    .min_w(px(0.))
                    .child(meta_line(
                        loc.pick("当前控制方", "Current Owner"),
                        active_label,
                        true,
                        t,
                        &mono_font,
                    ))
                    .child(meta_line(
                        loc.pick("冲突规则方", "Challenger Rule"),
                        challenger_label,
                        true,
                        t,
                        &mono_font,
                    )),
            );
        let keep_owner = active_owner.clone();
        let switch_owner = challenger.clone();
        let cancel: ModalCallback<WindowShell> = Rc::new(move |this, window, cx| {
            this.resolve_pending_automation_conflict(conflict_key, keep_owner.clone(), window, cx);
        });
        let confirm: ModalCallback<WindowShell> = Rc::new(move |this, window, cx| {
            this.resolve_pending_automation_conflict(
                conflict_key,
                switch_owner.clone(),
                window,
                cx,
            );
        });
        modals.push(modal_shell(
            model,
            ModalShellSpec::dialog(
                "host-automation-conflict",
                loc.pick(
                    "Iris · 解决播放自动规则冲突",
                    "Iris · Resolve Automation Rule Conflict",
                ),
                modal_w,
                modal_max_h,
                loc.pick("保留当前规则", "Keep Current Owner"),
                loc.pick("切换为新规则", "Switch to Challenger"),
                body.into_any_element(),
                cancel,
                confirm,
            ),
            t,
            cx,
        ));
    }

    modals
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_item_keys_include_installation_identity() {
        let mut item = ItemBindContext {
            item_name: "Photos".into(),
            source_plugin_id: Some("provider".into()),
            source_id: Some("library".into()),
            source_installation_id: Some("install-a".into()),
            entry_key: None,
            thumbnail_uri: None,
            is_folder: true,
        };
        let first = item_stable_key("sources", 0, &item);
        item.source_installation_id = Some("install-b".into());
        let second = item_stable_key("sources", 0, &item);
        assert_ne!(first, second);
        assert!(first.contains("install-a:provider:library"));
        assert!(second.contains("install-b:provider:library"));
    }

    #[test]
    fn flow_background_preserves_the_video_and_paints_each_other_pixel_once() {
        let bounds = Bounds::from_corners(point(px(2.), px(3.)), point(px(12.), px(11.)));
        for (left, top, right, bottom) in [
            (4., 5., 9., 10.),
            (0., 1., 7., 6.),
            (9., 7., 16., 14.),
            (0., 0., 14., 14.),
            (15., 15., 17., 17.),
            (6., 6., 6., 6.),
        ] {
            let video =
                Bounds::from_corners(point(px(left), px(top)), point(px(right), px(bottom)));
            let tiles = background_outside_video(bounds, video);
            for x in 0..18 {
                for y in 0..18 {
                    let pt = point(px(x as f32 + 0.5), px(y as f32 + 0.5));
                    let expected = bounds.contains(&pt) && !video.contains(&pt);
                    assert_eq!(
                        tiles.iter().filter(|tile| tile.contains(&pt)).count(),
                        usize::from(expected),
                        "{pt:?} for {video:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn slot_render_context_is_non_reentrant() {
        let bundle = Arc::new(iris_plugin_host::ValidatedWorkbenchBundle {
            main_view: None,
            auxiliary_views: Default::default(),
            derived_scope: Default::default(),
            locales: Default::default(),
            default_locale: None,
            icon_svgs: Default::default(),
            decor_svgs: Default::default(),
            component_slot_views: Default::default(),
        });
        let root_ctx = WorkbenchRenderCtx {
            plugin_id: "host.workbench".into(),
            digest_hex: "00".repeat(32),
            workbench_instance_id: iris_api::v2::Id(1),
            bundle: Arc::clone(&bundle),
            active_locale: "en".into(),
            system_locale: None,
            tokens: ThemeTokens::resolve("graphite", None),
            in_slot: false,
        };
        let slot_ctx = root_ctx
            .enter_slot("plugin.slot".into(), "11".repeat(32), Arc::clone(&bundle))
            .expect("top-level view may enter a component slot");
        assert!(slot_ctx.in_slot);
        // Re-entering any slot from within a slot view must be rejected to prevent recursion.
        assert!(
            slot_ctx
                .enter_slot("plugin.slot".into(), "11".repeat(32), bundle)
                .is_none()
        );
    }
}
