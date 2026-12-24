//! Layout container renderer (`Flow`, `Pages`, virtualized `List`/`Grid`, `Viewport`, `Slot`,
//! `Text`, and Flow `Button`) plus host-trusted `"graphite"` consent & guard modals.

mod flow;
mod grid;
mod modals;

use std::sync::Arc;

use gpui::{
    AccessibleAction, AnyElement, App, Context, Entity, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Role, SharedString, StatefulInteractiveElement, Styled, Window,
    div, prelude::FluentBuilder, px,
};
use iris_api::{FlowDirection, TextSpec, ViewNode};

pub(super) use self::flow::effective_flow_direction;
use self::flow::{
    FlowButtonSpec, FlowSpec, PagesSpec, TextNodeSpec, render_flow, render_flow_button,
    render_pages, render_text_node,
};
use self::grid::{GridSpec, ListSpec, render_grid, render_list};
pub(in crate::ui) use self::modals::{
    TrustedModal, TrustedModalKind, TrustedModalStack, render_trusted_workbench_modals,
};
use super::super::kit::hstack;
use super::super::views::model_listener;
use super::super::{IrisWindow, WindowShell};
use super::canvas::CanvasSpec;
use super::{
    ItemBindContext, WorkbenchRenderCtx, canvas, resolve_localized_text, resolve_view_color,
};
use crate::theme::ThemeTokens;

/// Shared layout geometry & binding context threaded through declarative workbench rendering.
#[derive(Clone, Copy)]
pub(super) struct LayoutNodeCtx<'a> {
    pub(super) model: &'a Entity<WindowShell>,
    pub(super) rctx: &'a WorkbenchRenderCtx,
    pub(super) item: Option<&'a ItemBindContext>,
    pub(super) fill_parent: bool,
    pub(super) allocated_w: f32,
    pub(super) allocated_h: f32,
}

impl<'a> LayoutNodeCtx<'a> {
    pub(super) fn root(
        model: &'a Entity<WindowShell>,
        rctx: &'a WorkbenchRenderCtx,
        allocated_w: f32,
        allocated_h: f32,
    ) -> Self {
        Self {
            model,
            rctx,
            item: None,
            fill_parent: true,
            allocated_w,
            allocated_h,
        }
    }

    /// Derives a root layout context for a mounted component slot view (`fill_parent: false`)
    /// so slot `Flow` roots size to their own controls instead of stretching across a toolbar row.
    pub(super) fn slot(
        model: &'a Entity<WindowShell>,
        rctx: &'a WorkbenchRenderCtx,
        allocated_w: f32,
        allocated_h: f32,
    ) -> Self {
        Self {
            model,
            rctx,
            item: None,
            fill_parent: false,
            allocated_w,
            allocated_h,
        }
    }

    pub(super) fn child(&self, fill_parent: bool, allocated_w: f32, allocated_h: f32) -> Self {
        Self {
            fill_parent,
            allocated_w,
            allocated_h,
            ..*self
        }
    }

    pub(super) fn with_item(
        &self,
        item: Option<&'a ItemBindContext>,
        fill_parent: bool,
        allocated_w: f32,
        allocated_h: f32,
    ) -> Self {
        Self {
            item,
            fill_parent,
            allocated_w,
            allocated_h,
            ..*self
        }
    }
}

/// Recursively renders any of the 13 declarative [`ViewNode`] variants inside a main workbench window.
pub(super) fn render_view_node(
    ctx: &LayoutNodeCtx<'_>,
    node: &ViewNode,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let t = ctx.rctx.tokens;
    match node {
        ViewNode::Canvas {
            id,
            size,
            background,
            children,
        } => canvas::render_canvas(
            ctx.model,
            ctx.rctx,
            &CanvasSpec {
                node_id: id.as_deref(),
                logical_size: *size,
                background: background.as_ref(),
                children,
                allocated_w: ctx.allocated_w,
                allocated_h: ctx.allocated_h,
            },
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
            ctx,
            &FlowSpec {
                id: id.as_deref(),
                direction: *direction,
                compact_below: *compact_below,
                gap: gap.unwrap_or(0.0),
                padding: padding.unwrap_or(0.0),
                background: background.as_ref(),
                children,
            },
            window,
            cx,
        ),
        ViewNode::Pages {
            id,
            start,
            children,
        } => render_pages(
            ctx,
            &PagesSpec {
                id: id.as_deref(),
                start,
                children,
            },
            window,
            cx,
        ),
        ViewNode::List {
            id,
            bind,
            item: item_tpl,
        } => render_list(
            ctx,
            &ListSpec {
                id,
                bind: *bind,
                item_tpl,
            },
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
            ctx,
            &GridSpec {
                id,
                bind: *bind,
                min_column_width: *min_column_width,
                gap: *gap,
                prefetch_rows: prefetch_rows.unwrap_or(1),
                item_tpl,
            },
            window,
            cx,
        ),
        ViewNode::Range {
            id,
            shape,
            hit_width,
            ..
        } => {
            let size = canvas::flow_range_size(shape, *hit_width, ctx.allocated_w);
            canvas::render_canvas(
                ctx.model,
                ctx.rctx,
                &CanvasSpec {
                    node_id: Some(id),
                    logical_size: size,
                    background: None,
                    children: std::slice::from_ref(node),
                    allocated_w: ctx.allocated_w,
                    allocated_h: size[1],
                },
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
            ctx,
            &FlowButtonSpec {
                node_id: id,
                action: *action,
                target: target.as_deref(),
                label: label.as_ref(),
                image: image.as_ref(),
                shape: shape.as_ref(),
                fill: fill.as_ref(),
                foreground: foreground.as_ref(),
                icon: icon.as_deref(),
            },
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
            ctx,
            &TextNodeSpec {
                id: id.as_deref(),
                bind: *bind,
                value: value.as_deref(),
                message_key: message_key.as_deref(),
                format: *format,
                foreground: foreground.as_ref(),
                font_size: *font_size,
            },
            cx,
        ),
        ViewNode::Viewport { id } => {
            // Embeds the window's single Viewport WITHOUT creating a new Session.
            div()
                .id(ctx.rctx.element_id("viewport", id))
                .flex_1()
                .min_w(px(0.))
                .min_h(px(0.))
                .w_full()
                .flex()
                .flex_col()
                .children(
                    ctx.rctx
                        .render_viewport
                        .map(|render| render(ctx.model, window, cx)),
                )
                .into_any_element()
        }
        ViewNode::Slot { id, accept } => render_slot(ctx, id, accept, window, cx),
        ViewNode::Region { id, fallback } => {
            canvas::render_flow_region(ctx.model, ctx.rctx, id, fallback, ctx.allocated_w, cx)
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
                ctx.model,
                ctx.rctx,
                &CanvasSpec {
                    node_id: id.as_deref(),
                    logical_size: sz,
                    background: None,
                    children: &single,
                    allocated_w: sz[0],
                    allocated_h: sz[1],
                },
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

// Host buttons share keyboard focus and accessible activation, including
// the entry point for configuring a provider from an empty source list.
pub(super) fn host_button(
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

/// Renders matching consenting plugin component slots (e.g. `accept: "media.tools"`)
/// with isolated pointer input and clean focus return if the plugin is removed.
fn render_slot(
    ctx: &LayoutNodeCtx<'_>,
    id: &str,
    accept: &str,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    if ctx.rctx.in_slot() {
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
        let shell = ctx.model.read(cx);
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
        let Some(slot_ctx) = ctx.rctx.enter_slot(
            id,
            slot_pid.clone(),
            &slot_view_id,
            slot_digest_hex,
            slot_bundle,
        ) else {
            continue;
        };
        let node_el = render_view_node(
            &LayoutNodeCtx::slot(ctx.model, &slot_ctx, ctx.allocated_w, ctx.allocated_h),
            &doc.root,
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

#[cfg(test)]
mod tests {
    use gpui::{Bounds, point, px};

    use super::flow::background_outside_video;
    use super::grid::item_stable_key;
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
            slot_scope: None,
            render_viewport: None,
        };
        let slot_ctx = root_ctx
            .enter_slot(
                "tools",
                "plugin.slot".into(),
                "quick_tools",
                "11".repeat(32),
                Arc::clone(&bundle),
            )
            .expect("top-level view may enter a component slot");
        assert!(slot_ctx.in_slot());
        // Slot element and button IDs must never collide with host workbench or sibling slots.
        assert_ne!(
            root_ctx.element_id("btn", "translate"),
            slot_ctx.element_id("btn", "translate")
        );
        assert_ne!(
            root_ctx.scoped_node_id("translate"),
            slot_ctx.scoped_node_id("translate")
        );
        let sibling_slot_ctx = root_ctx
            .enter_slot(
                "tools",
                "plugin.slot".into(),
                "extra_tools",
                "11".repeat(32),
                Arc::clone(&bundle),
            )
            .expect("second slot from same plugin may enter cleanly");
        assert_ne!(
            slot_ctx.element_id("flow", "root"),
            sibling_slot_ctx.element_id("flow", "root")
        );
        // Re-entering any slot from within a slot view must be rejected to prevent recursion.
        assert!(
            slot_ctx
                .enter_slot(
                    "tools",
                    "plugin.slot".into(),
                    "nested",
                    "11".repeat(32),
                    bundle
                )
                .is_none()
        );
    }
}
