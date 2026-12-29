//! `Flow`, `Pages`, `Button`, and `Text` layout renderers for custom declarative workbenches.

use gpui::{
    AnyElement, App, Bounds, Context, Entity, InteractiveElement, IntoElement, ObjectFit,
    ParentElement, Pixels, Role, SharedString, StatefulInteractiveElement, Styled, Window, div,
    fill, point, prelude::FluentBuilder, px, svg,
};
use iris_api::{
    ButtonShape, Color, FlowDirection, ImageBindSpec, LayoutDirection, TextFormat, TextSpec,
    ViewAction, ViewNode,
};

use super::super::super::kit::{IconSize, ellipsis_text, hstack, icon as kit_icon, text_label};
use super::super::super::{IrisWindow, TitlebarState, WindowShell};
use super::super::{
    ItemBindContext, PageTarget, WorkbenchButtonSpec, WorkbenchRenderCtx, bidi,
    bind_workbench_button_interactions, resolve_button_icon_uri, resolve_localized_text,
    resolve_view_color,
};
use super::{LayoutNodeCtx, host_button, render_empty_workbench_fallback, render_view_node};
use crate::assets::Icon;
use crate::theme::ThemeTokens;
use crate::ui::kit::{Button, stable_element_id, tip_in};
use crate::ui::views::model_listener;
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
            && shell
                .app
                .active_custom_workbench()
                .is_some_and(|wb| wb.pages.viewport_visible_in(ctx.path));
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
        if ctx.fill_parent && ctx.rctx.pages.page_id.is_some() {
            let shell = ctx.model.read(cx);
            let visit = ctx
                .rctx
                .pages
                .current(shell, |page| page.visit_id)
                .flatten();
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

    let child_rctx = ctx.rctx.with_direction(style.dir);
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

fn history_arrows(
    model: &Entity<WindowShell>,
    target: &PageTarget,
    dir: LayoutDirection,
    t: ThemeTokens,
    cx: &App,
) -> Option<AnyElement> {
    let shell = model.read(cx);
    let wb = shell.app.active_custom_workbench()?;
    let (can_back, can_fwd, visit) = target.read(wb, |state| {
        (
            state.can_go_back(),
            state.can_go_forward(),
            state.current().and_then(|v| v.visit_id),
        )
    })?;
    let (back_label, forward_label) = bidi::nav_cue_labels(shell.ui_locale(), dir);
    let nav = |back: bool, enabled: bool, label: &'static str| {
        let pages = target.clone();
        let id = stable_element_id(
            "wb-history",
            (
                target.instance.0,
                target.mount.as_ref().map(|s| s.generation),
                &target.path,
                &target.page_id,
                visit,
                back,
            ),
        );
        host_button(
            model,
            t,
            id,
            if back != dir.is_rtl() { "‹" } else { "›" },
            enabled,
            move |shell, w, cx| {
                if !shell.has_blocking_overlay()
                    && shell.app.active_custom_workbench().is_some_and(|wb| {
                        pages.read(wb, |s| s.current().and_then(|e| e.visit_id)) == Some(visit)
                    })
                {
                    pages.request(
                        shell,
                        if back { Nav::Back } else { Nav::Forward },
                        Some(w),
                        cx,
                    );
                }
            },
        )
        .border_0()
        .text_size(t.text_lg)
        .aria_label(label)
        .tooltip(tip_in(t, label, None))
        .into_any_element()
    };
    Some(
        hstack(2.)
            .flex_none()
            .children(bidi::mirror_horizontal_items(
                dir,
                vec![
                    nav(true, can_back, back_label),
                    nav(false, can_fwd, forward_label),
                ],
            ))
            .into_any_element(),
    )
}

/// Window-wide controls belong to the host, even when the plugin has no Pages node.
pub(in crate::ui) fn render_workbench_header(
    model: &Entity<WindowShell>,
    cx: &App,
) -> Option<AnyElement> {
    let m = model.read(cx);
    let wb = m.app.active_custom_workbench()?;
    let rctx = WorkbenchRenderCtx::from_workbench(m, wb, ThemeTokens::of(cx), None, None);
    let loc = m.ui_locale();
    let dir = rctx.layout_direction;
    let t = rctx.tokens;
    let pages_id = "header";
    let mut target = PageTarget::main(wb.workbench_instance_id);
    let mut groups = Vec::new();
    if let Some(path) = wb.navigation_path() {
        target.path = Some(path.into());
        target.page_id = wb
            .pages
            .get(path)?
            .current_page_id()
            .map(SharedString::from);
        groups.extend(history_arrows(model, &target, dir, t, cx));
    }
    let name = m.plugins().display_name(&wb.plugin_id);
    let title = target
        .visit(m)
        .map_or_else(|| name.clone(), |v| format!("{name} / {}", v.tab_label));
    groups.push(
        div()
            .flex_1()
            .min_w_0()
            .text_size(t.text_sm)
            .text_color(t.text)
            .child(ellipsis_text(title))
            .into_any_element(),
    );
    let open = loc.pick("打开文件", "Open file");
    let page = target.clone();
    let mut actions = vec![
        Button::compact_icon(rctx.element_id("open-file", pages_id), Icon::Folder, t)
            .aria_label(open)
            .tooltip(tip_in(t, open, None))
            .on_click(model_listener(model, move |shell, _, window, cx| {
                if !shell.has_blocking_overlay()
                    && shell
                        .app
                        .active_custom_workbench()
                        .and_then(|wb| page.read(wb, |_| ()))
                        .is_some()
                {
                    shell.trigger_workbench_open_local_file(window, cx);
                }
            })),
    ];
    if m.shell_presentation().titlebar != TitlebarState::Docked {
        let settings = loc.pick("设置", "Settings");
        actions.push(
            Button::compact_icon(rctx.element_id("settings", pages_id), Icon::Sliders, t)
                .aria_label(settings)
                .tooltip(tip_in(t, settings, None))
                .on_click(model_listener(model, |shell, _, w, cx| {
                    shell.open_settings(w, cx)
                })),
        );
        actions.push(
            host_button(
                model,
                t,
                rctx.element_id("exit", pages_id),
                loc.pick("换回 Iris 界面", "Back to Iris"),
                true,
                WindowShell::trigger_workbench_exit,
            )
            .into_any_element(),
        );
    }
    groups.push(
        hstack(6.)
            .flex_none()
            .children(bidi::mirror_horizontal_items(dir, actions))
            .into_any_element(),
    );

    Some(
        hstack(8.)
            .id(rctx.element_id("host-bar", pages_id))
            .min_w_0()
            .flex_1()
            .h(t.titlebar_h)
            .px(px(10.))
            .text_color(t.text)
            .children(bidi::mirror_horizontal_items(dir, groups))
            .into_any_element(),
    )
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
    let target = &ctx.rctx.pages;
    let Some(wb) = model.read(cx).app.active_custom_workbench() else {
        return div().into_any_element();
    };
    let Some((active_page_id, has_history)) = target.read(wb, |pages| {
        (
            pages.current_page_id().unwrap_or(start).to_owned(),
            pages.can_go_back() || pages.can_go_forward(),
        )
    }) else {
        return div().into_any_element();
    };
    let pages_id = id.unwrap_or("pages");
    let in_slot = ctx.rctx.in_slot();
    let mut page_ctx = ctx.rctx.clone();
    page_ctx.pages.page_id = Some(SharedString::from(&active_page_id));
    let host_bar = if has_history && (in_slot || wb.navigation_path() != Some(ctx.path)) {
        history_arrows(model, &page_ctx.pages, ctx.rctx.layout_direction, t, cx)
    } else {
        None
    };
    let host_bar_h = if host_bar.is_some() {
        f32::from(t.control_h_sm)
    } else {
        0.
    };
    let page_node = children
        .iter()
        .find(|c| c.id() == Some(active_page_id.as_str()))
        .or_else(|| children.iter().find(|c| c.id() == Some(start)))
        .or_else(|| children.first());

    let page_h = (ctx.allocated_h - host_bar_h).max(1.0);
    let page_content = match page_node {
        Some(ViewNode::Flow { children, .. } | ViewNode::Canvas { children, .. })
            if children.is_empty() && !in_slot =>
        {
            render_empty_workbench_fallback(model, t, cx)
        }
        Some(node) => render_view_node(
            &LayoutNodeCtx {
                rctx: &page_ctx,
                path: &iris_app::WorkbenchPages::page_path(ctx.path, &active_page_id),
                ..ctx.with_item(None, ctx.allocated_w, page_h)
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
        .children(host_bar)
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
        // Only opening the menu needs an owned snapshot of all action labels.
        let actions = || {
            let (visit, row) = rctx.pages.row(shell, item)?;
            shell.entry_action_digest(visit, row)?;
            Some((visit.plugin_id.as_str(), row.entry.actions.as_slice()))
        };
        let text = if spec.action == ViewAction::RunEntryAction {
            let Some(label) = actions()
                .filter(|(plugin, _)| *plugin == rctx.plugin_id)
                .and_then(|(_, choices)| {
                    choices.iter().find(|a| Some(a.id.as_str()) == spec.target)
                })
                .map(|a| a.label.clone())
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
                .and_then(|target| rctx.pages.component_input(shell, target))
                .is_none(),
            ViewAction::EntryActions => actions().is_none(),
            ViewAction::TranslateTrack => {
                shell.plugins().window().subtitle_translators().is_empty()
                    || shell.playback().readable_subtitle_tracks().is_empty()
            }
            ViewAction::NavigateBack => !shell
                .app
                .active_custom_workbench()
                .is_some_and(|wb| rctx.pages.read(wb, |p| p.can_go_back()) == Some(true)),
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

    // Lists and grids already scope their children by item. Standalone
    // fixed sources need that identity directly on the button.
    let elem_id = match fixed.as_ref() {
        Some(it) => rctx.element_id("btn", &format!("{}:{}", spec.node_id, it.stable_key())),
        None => rctx.element_id("btn", spec.node_id),
    };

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
            .pages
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
            parts.push(text_label(label_text, t.text_sm, fg).into_any_element());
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
        btn = bind_workbench_button_interactions(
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
        .hover(|s| s.opacity(0.9));
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    {
        btn = btn
            .relative()
            .child(model.read(cx).workbench_ui.probes.button(
                &rctx.plugin_id,
                spec.node_id.to_owned(),
                spec.action.as_str(),
                rctx.in_slot(),
                disabled,
            ));
    }

    btn.into_any_element()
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
