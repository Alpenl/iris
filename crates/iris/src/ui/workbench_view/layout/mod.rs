//! Layout container renderer (`Flow`, `Pages`, virtualized `List`/`Grid`, `Viewport`, `Slot`,
//! `Text`, and Flow `Button`) plus host-trusted `"graphite"` consent & guard modals.

mod catalog;
mod content;
mod flow;
mod grid;
mod modals;
mod tools;
pub(super) use tools::ToolChoices;
use tools::render_slot;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AccessibleAction, AnyElement, App, Context, Entity, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Role, SharedString, StatefulInteractiveElement, Styled,
    StyledImage, Window, div, prelude::FluentBuilder, px,
};
use iris_api::{FlowDirection, TextSpec, ViewNode};
use iris_app::WorkbenchPages;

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
    // Structural path, including only ancestors of this node. Adjacent
    // Pages and anonymous containers have no globally unique authored ID.
    path: &'a str,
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
            path: "",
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
            path: "",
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

// Positionless containers share a row in the canvas bounds. Vector graphics
// and positioned controls keep using the same aspect-fit transform.
fn canvas_containers(children: &[ViewNode]) -> impl Iterator<Item = (usize, &ViewNode)> + Clone {
    children.iter().enumerate().filter(|(_, node)| {
        matches!(
            node,
            ViewNode::Pages { .. }
                | ViewNode::Flow { .. }
                | ViewNode::Canvas { .. }
                | ViewNode::List { .. }
                | ViewNode::Grid { .. }
                | ViewNode::ContentPanel { .. }
                | ViewNode::Slot { .. }
                | ViewNode::Viewport { .. }
        )
    })
}

fn render_canvas_layout(
    ctx: &LayoutNodeCtx<'_>,
    children: &[ViewNode],
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> Option<AnyElement> {
    let containers = canvas_containers(children);
    let count = containers.clone().count();
    if count == 0 {
        return None;
    }
    let width = ctx.allocated_w / count as f32;
    let rendered: Vec<AnyElement> = containers
        .map(|(i, node)| {
            let path = WorkbenchPages::child_path(ctx.path, i);
            render_view_node(
                &LayoutNodeCtx {
                    path: &path,
                    ..ctx.child(true, width, ctx.allocated_h)
                },
                node,
                window,
                cx,
            )
        })
        .collect();
    let rendered = super::bidi::mirror_horizontal_items(ctx.rctx.layout_direction, rendered);
    let row = div()
        .absolute()
        .inset_0()
        .flex()
        .flex_row()
        .children(rendered);
    Some(row.into_any_element())
}

/// Render declarative layout children with their structural paths intact.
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
            render_canvas_layout(ctx, children, window, cx),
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
            layout_direction,
            align,
            compact_below,
            gap,
            padding,
            padding_start,
            padding_end,
            background,
            children,
        } => render_flow(
            ctx,
            &FlowSpec {
                id: id.as_deref(),
                direction: *direction,
                layout_direction: *layout_direction,
                align: *align,
                compact_below: *compact_below,
                gap: gap.unwrap_or(0.0),
                padding: padding.unwrap_or(0.0),
                padding_start: *padding_start,
                padding_end: *padding_end,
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
        } => {
            let spec = PagesSpec {
                id: id.as_deref(),
                start,
                children,
            };
            let mut scoped = ctx.rctx.clone();
            scoped.page_path = Some(ctx.path.to_owned());
            scoped.page_id = None;
            render_pages(
                &LayoutNodeCtx {
                    rctx: &scoped,
                    ..*ctx
                },
                &spec,
                window,
                cx,
            )
        }
        ViewNode::TimedText { id }
        | ViewNode::AudioLevels { id }
        | ViewNode::AudioSpectrum { id } => {
            super::media::render(ctx.model, ctx.rctx, id, node, None, cx)
        }
        ViewNode::PlaybackList { .. } => {
            let pages = ctx.rctx.page_target();
            let guard = Rc::new(move |shell: &WindowShell| {
                !shell.has_active_modal()
                    && shell
                        .app
                        .active_custom_workbench()
                        .is_some_and(|wb| pages.read(wb, |_| ()).is_some())
            });
            div()
                .flex_1()
                .min_h(px(0.))
                .min_w(px(0.))
                .overflow_hidden()
                .child(crate::ui::sidebar::playlist::render_workbench_playlist(
                    ctx.model, guard, cx,
                ))
                .into_any_element()
        }
        ViewNode::MediaCover { size, .. } => media_cover(ctx.model.read(cx), *size, t),
        ViewNode::SearchField { .. }
        | ViewNode::SourceFilters { .. }
        | ViewNode::SiblingPicker { .. }
        | ViewNode::NumberGrid { .. } => catalog::render(ctx, node, window, cx),
        ViewNode::List {
            id,
            source,
            title,
            bind,
            item: item_tpl,
        } => render_list(
            ctx,
            &ListSpec {
                id,
                source: source.as_ref(),
                title: title.as_deref(),
                bind: *bind,
                item_tpl,
            },
            window,
            cx,
        ),
        ViewNode::Grid {
            id,
            source,
            title,
            max_rows,
            bind,
            min_column_width,
            gap,
            prefetch_rows,
            item: item_tpl,
        } => render_grid(
            ctx,
            &GridSpec {
                id,
                source: source.as_ref(),
                title: title.as_deref(),
                max_rows: *max_rows,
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
                None,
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
        ViewNode::ComponentValue { id, field, .. } => tools::value(ctx, id, field, cx),
        ViewNode::ComponentSwitch {
            id,
            field,
            target,
            label,
            ..
        } => tools::switch(ctx, id, field, target, label, cx),
        ViewNode::Button {
            id,
            source,
            folder_target,
            subtitle,
            badge,
            show_progress,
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
                toggled: None,
                source: source.as_ref(),
                subtitle: subtitle.as_deref(),
                badge: badge.as_deref(),
                show_progress: *show_progress,
                action: *action,
                target: if *action == iris_api::ViewAction::OpenEntry
                    && ctx.item.is_some_and(|it| it.is_folder)
                {
                    folder_target.as_deref()
                } else {
                    target.as_deref()
                },
                label: label.as_ref(),
                image: image.as_ref(),
                shape: shape.as_ref(),
                fill: fill.as_ref(),
                foreground: foreground.as_ref(),
                icon: icon.as_deref(),
            },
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
        ViewNode::ContentPanel { id } => content::render(ctx, id, window, cx),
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
                None,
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
    model: &Entity<WindowShell>,
    target: &str,
    cx: &App,
    rctx: &WorkbenchRenderCtx,
    node: &ViewNode,
    allocated_w: f32,
) -> AnyElement {
    let shell = model.read(cx);
    let t = rctx.tokens;
    match node {
        ViewNode::TimedText { id }
        | ViewNode::AudioLevels { id }
        | ViewNode::AudioSpectrum { id } => {
            super::media::render(model, rctx, id, node, Some(target.to_owned()), cx)
        }
        ViewNode::MediaCover { size, .. } => media_cover(shell, *size, t),
        ViewNode::Flow {
            id,
            direction,
            layout_direction,
            align,
            compact_below,
            gap,
            padding,
            padding_start,
            padding_end,
            background,
            children,
        } => {
            let dir =
                super::bidi::resolve_container_direction(rctx.layout_direction, *layout_direction);
            let eff_dir = effective_flow_direction(*direction, *compact_below, allocated_w);
            let pad = padding.unwrap_or(0.0).max(0.0);
            let (pad_left, pad_right) =
                super::bidi::resolve_horizontal_padding(dir, pad, *padding_start, *padding_end);
            let inner_w = (allocated_w - pad_left - pad_right).max(1.0);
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
                .pt(px(pad))
                .pb(px(pad))
                .pl(px(pad_left))
                .pr(px(pad_right))
                .when_some(bg, |d, color| d.bg(color));
            container = match eff_dir {
                FlowDirection::Row => {
                    let mut c = container.flex_row().items_center();
                    match super::bidi::resolve_row_justify(dir, *align) {
                        Some(super::bidi::PhysicalJustify::Left) => c = c.justify_start(),
                        Some(super::bidi::PhysicalJustify::Center) => c = c.justify_center(),
                        Some(super::bidi::PhysicalJustify::Right) => c = c.justify_end(),
                        None => {}
                    }
                    c
                }
                FlowDirection::Column => {
                    let mut c = container.flex_col();
                    match super::bidi::resolve_column_cross_align(dir, *align) {
                        Some(super::bidi::PhysicalCrossAlign::Left) => c = c.items_start(),
                        Some(super::bidi::PhysicalCrossAlign::Center) => c = c.items_center(),
                        Some(super::bidi::PhysicalCrossAlign::Right) => c = c.items_end(),
                        None => {}
                    }
                    c
                }
            };
            let mut child_rctx = rctx.clone();
            child_rctx.layout_direction = dir;
            let mut rendered: Vec<AnyElement> = children
                .iter()
                .map(|c| render_auxiliary_view_node(model, target, cx, &child_rctx, c, inner_w))
                .collect();
            if matches!(eff_dir, FlowDirection::Row) {
                rendered = super::bidi::mirror_horizontal_items(dir, rendered);
            }
            container.children(rendered).into_any_element()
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
            let mut el = div()
                .id(SharedString::from(format!(
                    "wb-aux-text-{}-{}",
                    rctx.workbench_instance_id.0,
                    id.as_deref().unwrap_or("t")
                )))
                .w_full()
                .min_w(px(0.))
                .text_size(px(sz))
                .text_color(fg);
            if matches!(
                format,
                Some(
                    iris_api::TextFormat::Time
                        | iris_api::TextFormat::Speed
                        | iris_api::TextFormat::Percent
                )
            ) {
                el = el.font_family(rctx.fonts.mono.clone());
            }
            if rctx.layout_direction.is_rtl() {
                el = el.text_right();
            }
            el.child(text).into_any_element()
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
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    let click = action.clone();
    let weak = model.downgrade();
    div()
        .id(btn_id)
        .min_w(px(0.))
        .max_w_full()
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
        .child(crate::ui::kit::ellipsis_text_lines(label, 1))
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

fn history_key(ctx: &mut WorkbenchRenderCtx, branch: &str) -> SharedString {
    let scope = ctx.slot_scope.as_mut().expect("inside component");
    scope.push('/');
    scope.push_str(branch);
    ctx.element_id("history", "pages")
}

// A provider can remount with exactly the same authored path. GPUI gives
// each keyed state a distinct lifetime, including same-package remounts.
fn cancel_unmounted_range(range: &mut iris_app::WorkbenchRangeState, generation: u64) -> bool {
    let scope = format!("mount-{generation}/");
    range.cancel_targets(|id| id.starts_with(&scope))
}

fn mount_history(
    model: &Entity<WindowShell>,
    ctx: &mut WorkbenchRenderCtx,
    branch: &str,
    host_path: &str,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
    init: impl FnOnce() -> WorkbenchPages,
) {
    let key = history_key(ctx, branch);
    let state = window.use_keyed_state(key, cx, |_, cx| {
        let generation = cx.entity_id().as_u64();
        let weak = model.downgrade();
        cx.on_release(move |_, cx| {
            let _ = weak.update(cx, |shell, cx| {
                shell.app.unmount_component(generation);
                if let Some(wb) = shell.app.active_custom_workbench_mut()
                    && cancel_unmounted_range(&mut wb.range, generation)
                {
                    shell.notify_ui(cx);
                }
            });
        })
        .detach();
        Rc::new(RefCell::new(init()))
    });
    ctx.mount = Some(super::SlotMount {
        component: None,
        generation: state.entity_id().as_u64(),
        pages: Rc::downgrade(state.read(cx)),
        host_path: host_path.to_owned(),
    });
}

fn media_cover(shell: &WindowShell, size: u16, t: ThemeTokens) -> AnyElement {
    let cover = (!shell.settings().privacy_mode && shell.workbench_media_ready())
        .then(|| shell.plugin_playback_cover(None))
        .flatten();
    let frame = div()
        .size(px(f32::from(size)))
        .flex_shrink_0()
        .rounded_md()
        .overflow_hidden()
        .bg(t.panel);
    match cover {
        Some(image) => frame.child(
            gpui::img(image)
                .size_full()
                .object_fit(gpui::ObjectFit::Cover),
        ),
        None => frame
            .flex()
            .items_center()
            .justify_center()
            .text_color(t.text)
            .child("♫"),
    }
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, point, px};

    use super::flow::background_outside_video;
    use super::grid::item_stable_key;
    use super::*;

    #[test]
    fn canvas_layout_preserves_structural_indices_and_nested_page_routing() {
        let page = |id: &str| ViewNode::Canvas {
            id: Some(id.into()),
            size: [120., 80.],
            background: None,
            children: vec![],
        };
        let mut panel = page("panel");
        let ViewNode::Canvas { children, .. } = &mut panel else {
            unreachable!()
        };
        children.push(ViewNode::Pages {
            id: None,
            start: "info".into(),
            children: vec![page("info"), ViewNode::Viewport { id: "video".into() }],
        });
        let children = vec![
            ViewNode::Region {
                id: "decor".into(),
                fallback: vec![],
            },
            ViewNode::Pages {
                id: None,
                start: "home".into(),
                children: vec![page("home"), panel],
            },
            ViewNode::Pages {
                id: None,
                start: "tools".into(),
                children: vec![page("tools"), page("detail")],
            },
        ];
        assert_eq!(
            canvas_containers(&children)
                .map(|(i, _)| i)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
        let root = ViewNode::Canvas {
            id: None,
            size: [320., 240.],
            background: None,
            children,
        };
        iris_api::validate_workbench_view("main", &root, &Default::default()).unwrap();
        let mut pages = WorkbenchPages::from_view(&root);
        assert!(pages.navigate_to("/2", "detail", None, None));
        assert!(pages.hidden_viewport().is_some());
        let inner = "/1/page:panel/0";
        assert!(!pages.navigate_to(inner, "video", None, None));
        pages.reveal_viewport();
        assert!(pages.hidden_viewport().is_none());
        assert_eq!(pages.get(inner).unwrap().current_page_id(), Some("video"));
        assert!(pages.navigate_to(inner, "home", None, None));
        assert!(!pages.is_visible(inner));
        assert_eq!(pages.get("/2").unwrap().current_page_id(), Some("detail"));
    }

    #[test]
    fn source_item_keys_include_installation_identity() {
        let mut item = ItemBindContext {
            visit_id: None,
            item_name: "Photos".into(),
            source_plugin_id: Some("provider".into()),
            source_id: Some("library".into()),
            source_installation_id: Some("install-a".into()),
            entry_key: None,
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
            font_assets: Default::default(),
            component_scopes: Default::default(),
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
            fonts: crate::theme::ThemeFonts::builtin(),
            layout_direction: iris_api::LayoutDirection::Ltr,
            slot_scope: None,
            mount: None,
            page_path: None,
            page_id: None,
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
        // Anonymous siblings need distinct host controls even inside one mount.
        for ctx in [&root_ctx, &slot_ctx] {
            let button = |path: &str| {
                let mut branch = ctx.clone();
                branch.page_path = Some(path.into());
                branch.element_id("host-back", "pages")
            };
            assert_ne!(button("/0"), button("/1"));
            assert_eq!(button("/0"), button("/0"));
            assert_ne!(button("/page:one/0"), button("/page:two/0"));
        }
        let mut a = slot_ctx.clone();
        a.page_path = Some("/0".into());
        a.page_id = Some("detail".into());
        let mut b = a.clone();
        b.page_path = Some("/1".into());
        assert_ne!(a.scoped_node_id("seek"), b.scoped_node_id("seek"));
        b.page_path = a.page_path.clone();
        b.page_id = Some("player".into());
        assert_ne!(a.scoped_node_id("seek"), b.scoped_node_id("seek"));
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
        let mut mounted = slot_ctx.clone();
        let pages = Rc::new(RefCell::new(WorkbenchPages::default()));
        mounted.mount = Some(super::super::SlotMount {
            component: None,
            generation: 7,
            pages: Rc::downgrade(&pages),
            host_path: String::new(),
        });
        let old = mounted.scoped_node_id("seek");
        mounted.mount.as_mut().unwrap().generation = 70;
        let new = mounted.scoped_node_id("seek");
        assert_ne!(old, new);
        let mut range = iris_app::WorkbenchRangeState::default();
        assert!(range.press_bar(
            &old,
            0.25,
            Some(iris_app::RangeScale::Volume(100.)),
            iris_api::v2::Id(5)
        ));
        assert!(!range.is_dragging_target(&new));
        assert!(cancel_unmounted_range(&mut range, 7));
        assert!(!range.is_dragging());
        assert!(range.press_bar(
            &new,
            0.5,
            Some(iris_app::RangeScale::Seek(120.)),
            iris_api::v2::Id(5)
        ));
        assert!(!cancel_unmounted_range(&mut range, 7));
        assert!(range.is_dragging_target(&new));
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
