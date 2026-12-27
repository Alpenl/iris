//! `Flow`, `Pages`, `Button`, and `Text` layout renderers for custom declarative workbenches.

use gpui::{
    AccessibleAction, AnyElement, App, Bounds, Context, Entity, InteractiveElement, IntoElement,
    ObjectFit, ParentElement, Pixels, Role, SharedString, StatefulInteractiveElement, Styled,
    Window, div, fill, point, prelude::FluentBuilder, px, svg,
};
use iris_api::{
    ButtonShape, Color, FlowDirection, ImageBindSpec, LayoutDirection, TextFormat, TextSpec,
    ViewAction, ViewNode,
};

use super::super::super::kit::{IconSize, ellipsis_text, hstack, icon as kit_icon};
use super::super::super::{IrisWindow, TitlebarState, WindowShell};
use super::super::{
    ItemBindContext, WorkbenchButtonSpec, WorkbenchRenderCtx, bidi,
    bind_workbench_button_interactions, resolve_button_icon_uri, resolve_localized_text,
    resolve_view_color,
};
use super::{LayoutNodeCtx, host_button, render_empty_workbench_fallback, render_view_node};
use crate::assets::Icon;
use iris_app::WorkbenchNavigation as Nav;

/// Responsive `Flow` breakpoint: switches to `Column` strictly when `allocated_width < compact_below`
/// (`560.0` stays `Row`, `559.0` switches to `Column`).
pub(in crate::ui::workbench_view) fn effective_flow_direction(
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

/// Partition the background without overlapping translucent strips.
pub(super) fn background_outside_video(
    bounds: Bounds<Pixels>,
    video: Bounds<Pixels>,
) -> [Bounds<Pixels>; 4] {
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

pub(super) struct FlowContainerStyle {
    pub(super) dir: LayoutDirection,
    pub(super) eff_dir: FlowDirection,
    pub(super) pad: f32,
    pub(super) gap: f32,
    pub(super) inner_w: f32,
}

impl FlowContainerStyle {
    pub(super) fn finish_children(
        &self,
        container: gpui::Stateful<gpui::Div>,
        rendered: Vec<AnyElement>,
    ) -> AnyElement {
        let children = if matches!(self.eff_dir, FlowDirection::Row) {
            bidi::mirror_horizontal_items(self.dir, rendered)
        } else {
            rendered
        };
        container.children(children).into_any_element()
    }
}

pub(super) fn apply_flow_container_style(
    elem_id: SharedString,
    parent_dir: LayoutDirection,
    allocated_w: f32,
    node: &ViewNode,
    has_flex_child: bool,
    allow_wrap: bool,
) -> (gpui::Stateful<gpui::Div>, FlowContainerStyle) {
    let ViewNode::Flow {
        direction,
        layout_direction,
        align,
        compact_below,
        gap,
        padding,
        padding_start,
        padding_end,
        children,
        ..
    } = node
    else {
        return (
            div().id(elem_id),
            FlowContainerStyle {
                dir: parent_dir,
                eff_dir: FlowDirection::Column,
                pad: 0.0,
                gap: 0.0,
                inner_w: allocated_w.max(1.0),
            },
        );
    };
    let dir = bidi::resolve_container_direction(parent_dir, *layout_direction);
    let eff_dir = effective_flow_direction(*direction, *compact_below, allocated_w);
    let pad = padding.unwrap_or(0.0).max(0.0);
    let (pad_left, pad_right) =
        bidi::resolve_horizontal_padding(dir, pad, *padding_start, *padding_end);
    let g = gap.unwrap_or(0.0).max(0.0);
    let inner_w = (allocated_w - pad_left - pad_right).max(1.0);
    let mut container = div()
        .id(elem_id)
        .min_w(px(0.))
        .min_h(px(0.))
        .flex()
        .gap(px(g))
        .pt(px(pad))
        .pb(px(pad))
        .pl(px(pad_left))
        .pr(px(pad_right));
    container = match eff_dir {
        FlowDirection::Row if has_flex_child => container.flex_row(),
        FlowDirection::Row if allow_wrap => container.flex_row().items_center().flex_wrap(),
        FlowDirection::Row => container.flex_row().items_center(),
        FlowDirection::Column => container.flex_col(),
    };
    if matches!(eff_dir, FlowDirection::Row) {
        if matches!(children.as_slice(), [ViewNode::Slot { .. }]) {
            container = if dir.is_rtl() {
                container.w_full().justify_start()
            } else {
                container.w_full().justify_end()
            };
        } else {
            match bidi::resolve_row_justify(dir, *align) {
                Some(bidi::PhysicalJustify::Left) => container = container.justify_start(),
                Some(bidi::PhysicalJustify::Center) => container = container.justify_center(),
                Some(bidi::PhysicalJustify::Right) => container = container.justify_end(),
                None => {}
            }
        }
    } else {
        match bidi::resolve_column_cross_align(dir, *align) {
            Some(bidi::PhysicalCrossAlign::Left) => container = container.items_start(),
            Some(bidi::PhysicalCrossAlign::Center) => container = container.items_center(),
            Some(bidi::PhysicalCrossAlign::Right) => container = container.items_end(),
            None => {}
        }
    }
    (
        container,
        FlowContainerStyle {
            dir,
            eff_dir,
            pad,
            gap: g,
            inner_w,
        },
    )
}

// A nested flow holding a native viewport or virtual list needs a definite
// cross-axis size. Centered, wrapping rows otherwise measure its height as zero.
fn needs_viewport_space(node: &ViewNode) -> bool {
    match node {
        ViewNode::Viewport { .. }
        | ViewNode::ContentPanel { .. }
        | ViewNode::PlaybackList { .. }
        | ViewNode::TimedText { .. }
        | ViewNode::List { .. }
        | ViewNode::NumberGrid { .. }
        | ViewNode::Grid { max_rows: None, .. }
        | ViewNode::Pages { .. } => true,
        ViewNode::Flow { children, .. } => children.iter().any(needs_viewport_space),
        _ => false,
    }
}

pub(super) fn render_flow(
    ctx: &LayoutNodeCtx<'_>,
    node: &ViewNode,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let ViewNode::Flow {
        id,
        background,
        children,
        ..
    } = node
    else {
        return div().into_any_element();
    };
    let t = ctx.rctx.tokens;
    let has_flex_child = children.iter().any(needs_viewport_space);
    let (mut container, style) = apply_flow_container_style(
        ctx.rctx.element_id("flow", id.as_deref().unwrap_or("flow")),
        ctx.rctx.layout_direction,
        ctx.allocated_w,
        node,
        has_flex_child,
        true,
    );
    let inner_h = (ctx.allocated_h - style.pad * 2.0).max(1.0);
    let bg = background
        .as_ref()
        .map(|c| resolve_view_color(Some(c), t.window_bg, t));

    // libmpv composites below GPUI. A Flow's background must leave the
    // native viewport transparent. The viewport probe runs in prepaint,
    // so even a resize uses the current frame's bounds, not the last layout.
    if let Some(color) = bg {
        let shell = ctx.model.read(cx);
        let has_video = !ctx.rctx.in_slot()
            && shell.app.active_custom_workbench().is_some_and(|wb| {
                children.iter().enumerate().any(|(index, child)| {
                    super::super::active_subtree_contains(
                        child,
                        &iris_app::WorkbenchPages::child_path(ctx.path, index),
                        &wb.pages,
                        &|node| matches!(node, ViewNode::Viewport { .. }),
                    )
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

    if has_flex_child || ctx.fill_parent {
        container = container.flex_1().w_full();
    } else {
        container = container.flex_shrink_0();
    }

    // A compact column can be taller than its window. Keep its controls
    // reachable without scrolling a native surface or a virtualized list.
    if !has_flex_child {
        container = container.max_h(px(ctx.allocated_h)).overflow_y_scroll();
        if ctx.fill_parent && ctx.rctx.page_id.is_some() {
            let shell = ctx.model.read(cx);
            let visit = ctx
                .rctx
                .page_target()
                .current(shell)
                .and_then(|page| page.visit_id);
            let (scroll, _) = shell.workbench_ui.collection_scroll(
                ctx.rctx.element_id("page-flow", ctx.path),
                visit,
                None,
                shell.plugins().catalog_visits(),
            );
            container = container.track_scroll(&scroll);
            #[cfg(any(debug_assertions, feature = "devtools"))]
            if !ctx.rctx.in_slot() {
                *shell.workbench_ui.page_scroll.borrow_mut() = Some(scroll);
            }
        }
    }

    let count = children.len().max(1) as f32;
    let child_w = match style.eff_dir {
        FlowDirection::Row => ((style.inner_w - style.gap * (count - 1.0)) / count).max(80.0),
        FlowDirection::Column => style.inner_w,
    };
    let child_h = match style.eff_dir {
        FlowDirection::Row => inner_h,
        FlowDirection::Column => {
            let available = (inner_h - style.gap * (count - 1.0)).max(1.0);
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

    let mut child_rctx = ctx.rctx.clone();
    child_rctx.layout_direction = style.dir;
    let rendered: Vec<AnyElement> = children
        .iter()
        .enumerate()
        .map(|(index, child)| {
            let cw = match child {
                ViewNode::Slot { .. } => style.inner_w,
                ViewNode::Canvas { size, .. } => size[0].min(style.inner_w),
                ViewNode::TimedText { .. }
                | ViewNode::PlaybackList { .. }
                | ViewNode::NumberGrid { .. }
                | ViewNode::Grid { .. }
                | ViewNode::List { .. }
                | ViewNode::Viewport { .. } => style.inner_w,
                _ => child_w,
            };
            let ch = match child {
                ViewNode::Canvas { size, .. } => size[1].min(inner_h),
                _ => child_h,
            };
            let path = iris_app::WorkbenchPages::child_path(ctx.path, index);
            render_view_node(
                &LayoutNodeCtx {
                    rctx: &child_rctx,
                    path: &path,
                    ..ctx.child(false, cw, ch)
                },
                child,
                window,
                cx,
            )
        })
        .collect();
    style.finish_children(container, rendered)
}

pub(super) fn render_pages(
    ctx: &LayoutNodeCtx<'_>,
    id: Option<&str>,
    start: &str,
    children: &[ViewNode],
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let model = ctx.model;
    let t = ctx.rctx.tokens;
    let (active_page_id, can_back, can_fwd, loc, visit_tabs) = {
        let m = model.read(cx);
        let target = ctx.rctx.page_target();
        let (active_id, wb_back, wb_fwd) = m
            .app
            .active_custom_workbench()
            .and_then(|wb| {
                target.read(wb, |pages| {
                    (
                        pages.current_page_id().unwrap_or(start).to_owned(),
                        pages.can_go_back(),
                        pages.can_go_forward(),
                    )
                })
            })
            .unwrap_or_else(|| (start.to_owned(), false, false));
        let visits = m.plugins().catalog_visits();
        let active_vid = target.visit(m).map(|v| v.visit_id);
        let tabs: Vec<(u64, String, bool)> = visits
            .ordered_visits()
            .into_iter()
            .filter(|v| v.is_workbench_tab())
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
    let dir = ctx.rctx.layout_direction;
    let (back_label, forward_label) = bidi::nav_cue_labels(loc, dir);
    let back = ctx.rctx.page_target();
    let forward = back.clone();
    let pages_id = id.unwrap_or("pages");
    let mut nav_buttons: Vec<AnyElement> = vec![
        host_button(
            model,
            t,
            ctx.rctx.element_id("host-back", pages_id),
            back_label,
            can_back,
            move |shell, window, cx| {
                back.request(shell, Nav::Back, Some(window), cx);
            },
        )
        .into_any_element(),
        host_button(
            model,
            t,
            ctx.rctx.element_id("host-forward", pages_id),
            forward_label,
            can_fwd,
            move |shell, window, cx| {
                forward.request(shell, Nav::Forward, Some(window), cx);
            },
        )
        .into_any_element(),
    ];
    if !ctx.rctx.in_slot() && model.read(cx).hidden_playback_page().is_some() {
        nav_buttons.push(
            host_button(
                model,
                t,
                "wb-host-now-playing",
                loc.pick("播放页", "Now Playing"),
                true,
                WindowShell::show_workbench_playback,
            )
            .into_any_element(),
        );
    }
    let nav_group = hstack(6.)
        .children(bidi::mirror_horizontal_items(dir, nav_buttons))
        .into_any_element();

    let action_group = (!ctx.rctx.in_slot()).then(|| {
        let mut actions = vec![
            host_button(
                model,
                t,
                "wb-host-open-local",
                loc.pick("打开本地文件", "Open Local File"),
                true,
                WindowShell::trigger_workbench_open_local_file,
            )
            .into_any_element(),
        ];
        if model.read(cx).shell_presentation().titlebar != TitlebarState::Docked {
            actions.push(
                host_button(
                    model,
                    t,
                    "wb-host-exit-wb",
                    loc.pick("退出工作台", "Exit Workbench"),
                    true,
                    WindowShell::trigger_workbench_exit,
                )
                .into_any_element(),
            );
        }
        hstack(6.)
            .children(bidi::mirror_horizontal_items(dir, actions))
            .into_any_element()
    });

    let tab_strip = (!ctx.rctx.in_slot() && visit_tabs.len() > 1).then(|| {
        let tab_els: Vec<AnyElement> = visit_tabs
            .into_iter()
            .map(|(vid, tab_label, active)| {
                let click_pages = ctx.rctx.page_target();
                let a11y_pages = click_pages.clone();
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
                    .on_click(move |_, window, cx| {
                        let _ = weak_tab.update(cx, |shell, cx| {
                            click_pages.request(shell, Nav::Activate(vid), Some(window), cx);
                        });
                    })
                    .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                        let _ = weak_a11y.update(cx, |shell, cx| {
                            a11y_pages.request(shell, Nav::Activate(vid), Some(window), cx);
                        });
                    })
                    .child(ellipsis_text(tab_label))
                    .into_any_element()
            })
            .collect();
        hstack(4.)
            .flex_1()
            .min_w(px(0.))
            .overflow_hidden()
            .when(dir.is_rtl(), |s| s.justify_end())
            .children(bidi::mirror_horizontal_items(dir, tab_els))
            .into_any_element()
    });

    let mut bar_groups: Vec<AnyElement> = vec![nav_group];
    if let Some(tabs) = tab_strip {
        bar_groups.push(tabs);
    }
    if let Some(actions) = action_group {
        bar_groups.push(actions);
    }
    let host_bar = div()
        .id(ctx.rctx.element_id("host-bar", pages_id))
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
        .children(bidi::mirror_horizontal_items(dir, bar_groups));

    let page_node = children
        .iter()
        .find(|c| c.id() == Some(active_page_id.as_str()))
        .or_else(|| children.iter().find(|c| c.id() == Some(start)))
        .or_else(|| children.first());

    let page_h = (ctx.allocated_h - host_bar_h).max(1.0);
    let mut page_ctx = ctx.rctx.clone();
    page_ctx.page_id = Some(active_page_id.clone());
    let page_content = match page_node {
        Some(node) => render_view_node(
            &LayoutNodeCtx {
                rctx: &page_ctx,
                path: &iris_app::WorkbenchPages::page_path(ctx.path, &active_page_id),
                ..ctx.with_item(None, true, ctx.allocated_w, page_h)
            },
            node,
            window,
            cx,
        ),
        None => render_empty_workbench_fallback(model, t, cx),
    };

    div()
        .id(ctx.rctx.element_id("pages", pages_id))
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
                .id(ctx.rctx.element_id("page", &active_page_id))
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

/// The scroll extent and the painted card must use the same clamped cover
/// and single-line caption metrics, including the button border.
pub(super) fn poster_height(width: f32, aspect: Option<[u32; 2]>) -> f32 {
    let ratio = aspect
        .filter(|[w, h]| *w > 0 && *h > 0)
        .map_or(1.5, |[w, h]| h as f32 / w as f32);
    (width.clamp(64.0, 360.0) * ratio).clamp(64.0, 380.0)
}

pub(super) fn caption_height(text_size: Pixels) -> f32 {
    (f32::from(text_size) * 1.5).ceil() + 12.0
}

pub(super) struct FlowButtonSpec<'a> {
    pub(super) source: Option<&'a iris_api::CatalogSource>,
    pub(super) subtitle: Option<&'a TextSpec>,
    pub(super) badge: Option<&'a TextSpec>,
    pub(super) show_progress: bool,
    pub(super) toggled: Option<bool>,
    pub(super) node_id: &'a str,
    pub(super) action: ViewAction,
    pub(super) target: Option<&'a str>,
    pub(super) label: Option<&'a TextSpec>,
    pub(super) image: Option<&'a ImageBindSpec>,
    pub(super) shape: Option<&'a ButtonShape>,
    pub(super) fill: Option<&'a Color>,
    pub(super) foreground: Option<&'a Color>,
    pub(super) icon: Option<&'a str>,
}

pub(super) fn render_flow_button(
    ctx: &LayoutNodeCtx<'_>,
    spec: &FlowButtonSpec<'_>,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let model = ctx.model;
    let rctx = ctx.rctx;
    let fixed = spec
        .source
        .and_then(|src| super::catalog::source_item(ctx, src, cx));
    let item = fixed.as_ref().or(ctx.item);
    let t = rctx.tokens;
    let (label_text, icon_uri, disabled) = {
        let shell = model.read(cx);
        let text = if spec.action == ViewAction::RunEntryAction {
            let Some(label) = shell
                .entry_menu(&rctx.page_target(), item)
                .filter(|m| m.plugin_id == rctx.plugin_id)
                .and_then(|m| {
                    m.choices
                        .into_iter()
                        .find(|a| Some(a.id.as_str()) == spec.target)
                })
                .map(|a| a.label)
            else {
                return div().into_any_element();
            };
            label
        } else {
            spec.label
                .map(|label_spec| resolve_localized_text(shell, rctx, label_spec, item, None))
                .unwrap_or_default()
        };
        let ic = spec
            .icon
            .and_then(|ic| resolve_button_icon_uri(shell, rctx, ic, spec.action));
        let is_disabled = match spec.action {
            ViewAction::InvokeComponentCommand => spec
                .target
                .and_then(|target| rctx.page_target().component_input(shell, target))
                .is_none(),
            ViewAction::EntryActions => shell.entry_menu(&rctx.page_target(), item).is_none(),
            ViewAction::TranslateTrack => {
                shell.plugins().window().subtitle_translators().is_empty()
                    || shell.playback().readable_subtitle_tracks().is_empty()
            }
            ViewAction::NavigateBack => !shell
                .app
                .active_custom_workbench()
                .is_some_and(|wb| rctx.page_target().read(wb, |p| p.can_go_back()) == Some(true)),
            _ => !shell.workbench_button_enabled(spec.action),
        };
        (text, ic, is_disabled)
    };

    let aria_label = if !label_text.trim().is_empty() {
        label_text.clone()
    } else {
        spec.node_id.to_owned()
    };
    let aria_label = if rctx.in_slot() {
        format!("{aria_label} · {}", rctx.plugin_id)
    } else {
        aria_label
    };
    let bg = if disabled {
        t.window_bg
    } else {
        resolve_view_color(spec.fill, t.panel, t)
    };
    let fg = if disabled {
        t.text_faint
    } else {
        resolve_view_color(spec.foreground, t.text, t)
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
    let elem_id = rctx.element_id("btn", &format!("{}{item_key_suffix}", spec.node_id));

    let mut btn = div()
        .id(elem_id)
        .border_1()
        .border_color(if spec.fill.is_some() { bg } else { t.line })
        .bg(bg)
        .text_color(fg)
        .role(Role::Button)
        .when_some(spec.toggled, |button, value| {
            button.role(Role::Switch).aria_toggled(value.into())
        })
        .aria_label(aria_label);

    match spec.shape {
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

    if let Some(image_spec) = spec.image {
        let poster_h = poster_height(ctx.allocated_w, image_spec.aspect);
        let glyph = if item.is_some_and(|it| it.is_folder) {
            Icon::Folder
        } else {
            Icon::Video
        };
        let shell = model.read(cx);
        let cover = rctx
            .page_target()
            .entry_target(shell, item)
            .map(|target| (target.visit_id, target.key));
        let progress = cover
            .as_ref()
            .and_then(|(id, key)| {
                shell
                    .plugins()
                    .live_catalog_visit(*id)?
                    .find_entry(key)?
                    .entry
                    .watched_ratio
            })
            .filter(|_| spec.show_progress);
        let resolve = |s: &TextSpec| resolve_localized_text(shell, rctx, s, item, None);
        let badge = spec.badge.map(resolve).filter(|s| !s.is_empty());
        let subtitle = spec.subtitle.map(resolve);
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
                    .child(kit_icon(glyph, IconSize::Lg, t.text_dim, t))
                    .when_some(cover, |d, (visit, key)| {
                        let model = model.clone();
                        let background = t.window_bg;
                        // Lists lay out off-screen rows too. Only visible posters
                        // participate in the window's shared cover demand.
                        d.relative().child(
                            gpui::canvas(
                                move |rect, window, cx| {
                                    if rect.intersect(&window.content_mask().bounds).is_empty() {
                                        return None;
                                    }
                                    model.read(cx).plugin_visit_cover(visit, key)
                                },
                                move |rect, image, window, _| {
                                    if let Some(image) = image {
                                        let target =
                                            ObjectFit::Cover.get_bounds(rect, image.size(0));
                                        window.paint_quad(fill(rect, background));
                                        let _ = window.paint_image(
                                            rect,
                                            target,
                                            Default::default(),
                                            image,
                                            0,
                                            false,
                                        );
                                    }
                                },
                            )
                            .absolute()
                            .inset_0()
                            .size_full(),
                        )
                    }),
            )
            .when_some(badge, |d, b| {
                d.child(
                    div()
                        .absolute()
                        .top(px(6.))
                        .right(px(6.))
                        .px(px(5.))
                        .rounded(t.radius_sm)
                        .bg(t.panel)
                        .text_size(t.text_xs)
                        .child(b),
                )
            })
            .when_some(progress, |d, p| {
                d.child(
                    div()
                        .absolute()
                        .top(px(poster_h - 3.))
                        .left_0()
                        .h(px(3.))
                        .w(gpui::relative(p.clamp(0., 1.)))
                        .bg(t.accent),
                )
            })
            .when(spec.label.is_some(), |d| {
                let caption = caption_height(t.text_sm);
                d.child(
                    div()
                        .w_full()
                        .px(px(8.))
                        .py(px(6.))
                        .h(px(caption))
                        .line_height(px(caption - 12.0))
                        .text_size(t.text_sm)
                        .text_color(fg)
                        .when(rctx.layout_direction.is_rtl(), |el| el.text_right())
                        .child(ellipsis_text(label_text.clone())),
                )
            })
            .when_some(subtitle, |d, s| {
                d.child(
                    div()
                        .w_full()
                        .px(px(8.))
                        .h(px(caption_height(t.text_sm)))
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .child(ellipsis_text(s)),
                )
            });
    } else {
        let mut parts: Vec<AnyElement> = Vec::with_capacity(2);
        if let Some(uri) = icon_uri {
            parts.push(
                svg()
                    .path(uri)
                    .size(px(15.))
                    .flex_none()
                    .text_color(fg)
                    .into_any_element(),
            );
        }
        if !label_text.is_empty() {
            parts.push(
                div()
                    .text_size(t.text_sm)
                    .text_color(fg)
                    .child(label_text)
                    .into_any_element(),
            );
        }
        btn = btn
            .px(px(12.))
            .py(px(6.))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .children(bidi::mirror_horizontal_items(rctx.layout_direction, parts));
    }

    if !disabled {
        btn = attach_flow_button_handlers(btn, model, cx, rctx, spec, item);
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    {
        let probes = model.read(cx).workbench_ui.probes.buttons.clone();
        let plugin_id = rctx.plugin_id.clone();
        let node_id = spec.node_id.to_owned();
        let action = spec.action.as_str();
        let in_slot = rctx.in_slot();
        btn = btn.relative().child(
            gpui::canvas(
                move |rect, window, _| {
                    let bounds = rect.intersect(&window.content_mask().bounds);
                    if bounds.size.width > px(0.) && bounds.size.height > px(0.) {
                        probes
                            .borrow_mut()
                            .push(super::super::WorkbenchButtonProbe {
                                plugin_id,
                                node_id,
                                action,
                                in_slot,
                                disabled,
                                bounds,
                            });
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
            .size_full(),
        );
    }

    btn.into_any_element()
}

fn attach_flow_button_handlers(
    btn: gpui::Stateful<gpui::Div>,
    model: &Entity<WindowShell>,
    cx: &App,
    rctx: &WorkbenchRenderCtx,
    spec: &FlowButtonSpec<'_>,
    item: Option<&ItemBindContext>,
) -> gpui::Stateful<gpui::Div> {
    bind_workbench_button_interactions(
        btn,
        model,
        cx,
        rctx,
        WorkbenchButtonSpec {
            node_id: spec.node_id,
            action: spec.action,
            target: spec.target,
            item,
        },
        |_| true,
    )
    .hover(|s| s.opacity(0.9))
}

pub(super) fn render_resolved_text(
    shell: &WindowShell,
    rctx: &WorkbenchRenderCtx,
    elem_id: SharedString,
    node: &ViewNode,
    item: Option<&ItemBindContext>,
    full_width: bool,
) -> AnyElement {
    let ViewNode::Text {
        bind,
        value,
        message_key,
        format,
        foreground,
        font_size,
        ..
    } = node
    else {
        return div().into_any_element();
    };
    let t = rctx.tokens;
    let text_spec = TextSpec {
        bind: *bind,
        value: value.clone(),
        message_key: message_key.clone(),
    };
    let text = resolve_localized_text(shell, rctx, &text_spec, item, *format);
    let fg = resolve_view_color(foreground.as_ref(), t.text, t);
    let sz = font_size.unwrap_or(14.0);
    let mut el = div()
        .id(elem_id)
        .when(full_width, |d| d.w_full())
        .min_w(px(0.))
        .text_size(px(sz))
        .text_color(fg);
    if matches!(
        format,
        Some(TextFormat::Time | TextFormat::Speed | TextFormat::Percent)
    ) {
        el = el.font_family(rctx.fonts.mono.clone());
    }
    if rctx.layout_direction.is_rtl() {
        el = el.text_right();
    }
    el.child(text).into_any_element()
}
