//! Layout container renderer (`Flow`, `Pages`, virtualized `List`/`Grid`, `Viewport`, `Slot`,
//! `Text`, and Flow `Button`) plus host-trusted `"graphite"` consent & guard modals.

mod catalog;
mod content;
mod flow;
mod grid;
mod modals;
mod tools;
pub(super) use catalog::EpisodeIndex;
pub(super) use tools::ToolChoices;
use tools::render_slot;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AccessibleAction, AnyElement, App, Context, Entity, InteractiveElement, IntoElement,
    ParentElement, Role, SharedString, StatefulInteractiveElement, Styled, StyledImage, Window,
    div, prelude::FluentBuilder, px,
};
use iris_api::ViewNode;
use iris_app::WorkbenchPages;

#[cfg(test)]
pub(super) use self::flow::effective_flow_direction;
pub(in crate::ui) use self::flow::render_workbench_header;
use self::flow::{
    FlowButtonSpec, apply_flow_container_style, render_flow, render_flow_button, render_pages,
    render_resolved_text,
};
use self::grid::{render_grid, render_list};
pub(in crate::ui) use self::modals::{
    TrustedModal, TrustedModalKind, TrustedModalStack, render_trusted_workbench_modals,
};
use super::super::kit::hstack;
use super::super::views::model_listener;
use super::super::{IrisWindow, WindowShell};
use super::canvas::CanvasSpec;
use super::{ItemBindContext, WorkbenchRenderCtx, canvas, resolve_view_color};
use crate::theme::ThemeTokens;
use crate::ui::kit::text_label;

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
            // A mounted flow sizes to its controls inside the host toolbar.
            fill_parent: !rctx.in_slot(),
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
        allocated_w: f32,
        allocated_h: f32,
    ) -> Self {
        Self {
            item,
            ..self.child(true, allocated_w, allocated_h)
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
        ViewNode::Flow { .. } => render_flow(ctx, node, window, cx),
        ViewNode::Pages {
            id,
            start,
            children,
        } => {
            let mut scoped = ctx.rctx.clone();
            scoped.pages.path = Some(ctx.path.into());
            scoped.pages.page_id = None;
            render_pages(
                &LayoutNodeCtx {
                    rctx: &scoped,
                    ..*ctx
                },
                id.as_deref(),
                start,
                children,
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
            let pages = ctx.rctx.pages.clone();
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
        ViewNode::List { .. } => render_list(ctx, node, window, cx),
        ViewNode::Grid { .. } => render_grid(ctx, node, window, cx),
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
        ViewNode::Text { id, .. } => render_resolved_text(
            ctx.model.read(cx),
            ctx.rctx,
            ctx.rctx.element_id("text", id.as_deref().unwrap_or("t")),
            node,
            ctx.item,
            false,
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
            background,
            children,
            ..
        } => {
            let elem_id = SharedString::from(format!(
                "wb-aux-flow-{}-{}",
                rctx.pages.instance.0,
                id.as_deref().unwrap_or("root")
            ));
            let (container, style) = apply_flow_container_style(
                elem_id,
                rctx.layout_direction,
                allocated_w,
                node,
                false,
                false,
            );
            let bg = background
                .as_ref()
                .map(|c| resolve_view_color(Some(c), t.window_bg, t));
            let container = container
                .flex_1()
                .size_full()
                .when_some(bg, |d, color| d.bg(color));
            let child_rctx = rctx.with_direction(style.dir);
            let rendered = children
                .iter()
                .map(|c| {
                    render_auxiliary_view_node(model, target, cx, &child_rctx, c, style.inner_w)
                })
                .collect();
            style.finish_children(container, rendered)
        }
        ViewNode::Text { id, .. } => render_resolved_text(
            shell,
            rctx,
            SharedString::from(format!(
                "wb-aux-text-{}-{}",
                rctx.pages.instance.0,
                id.as_deref().unwrap_or("t")
            )),
            node,
            None,
            true,
        ),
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
    action: impl Fn(&mut WindowShell, &mut Window, &mut Context<WindowShell>) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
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
            let action = Rc::new(action);
            let click = action.clone();
            let weak = model.downgrade();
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
        .child(text_label(
            loc.pick("这一页没有内容", "This page is empty"),
            t.text_md,
            t.text_muted,
        ))
        .child(
            hstack(8.)
                .child(host_button(
                    model,
                    t,
                    "wb-fallback-open-file",
                    loc.pick("打开文件", "Open file"),
                    true,
                    WindowShell::trigger_workbench_open_local_file,
                ))
                .child(host_button(
                    model,
                    t,
                    "wb-fallback-exit",
                    loc.pick("换回 Iris 界面", "Back to Iris"),
                    true,
                    WindowShell::trigger_workbench_exit,
                )),
        )
        .into_any_element()
}

// A provider can remount with exactly the same authored path. GPUI gives
// each keyed state a distinct lifetime, including same-package remounts.
fn cancel_unmounted_range(range: &mut iris_app::WorkbenchRangeState, generation: u64) -> bool {
    let scope = format!("mount-{generation}/");
    range.cancel_targets(|id| id.starts_with(&scope))
}

pub(super) fn now_playing(
    model: &Entity<WindowShell>,
    shell: &WindowShell,
    t: ThemeTokens,
    height: f32,
    width: f32,
) -> AnyElement {
    use crate::assets::Icon;
    use crate::ui::kit::{Button, ellipsis_text, tip_in};
    use iris_core::player::format_time;
    let loc = shell.ui_locale();
    let view = shell.playback_view();
    let state = view.state();
    let title = view
        .current_title()
        .map(str::to_owned)
        .or_else(|| {
            view.current()?
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| loc.pick("正在播放", "Now playing").to_owned());
    let (glyph, label) = if state.paused {
        (Icon::Play, loc.pick("播放", "Play"))
    } else {
        (Icon::Pause, loc.pick("暂停", "Pause"))
    };
    let generation = shell.playback().load_generation();
    let elapsed = format_time(state.time_pos);
    let time = if state.duration > 0. {
        format!("{elapsed} / {}", format_time(state.duration))
    } else {
        elapsed
    };
    hstack(10.)
        .id("wb-now-playing")
        .w_full()
        .flex_none()
        .h(px(height))
        .px(px(12.))
        .border_t_1()
        .border_color(t.line)
        .bg(t.panel)
        .text_size(t.text_sm)
        .text_color(t.text)
        .when(width >= 500. && !shell.settings().privacy_mode, |row| {
            row.child(media_cover(shell, 28, t))
        })
        .child(div().min_w_0().flex_1().child(ellipsis_text(title)))
        .when(width >= 380., |row| {
            row.child(text_label(time, t.text_sm, t.text_dim))
        })
        .child(
            Button::compact_icon("wb-play-toggle", glyph, t)
                .aria_label(label)
                .tooltip(tip_in(t, label, None))
                .disabled(!shell.workbench_media_ready())
                .on_click(model_listener(model, move |shell, _, window, cx| {
                    if !shell.has_blocking_overlay()
                        && shell.hidden_playback_page().is_some()
                        && shell.workbench_media_ready()
                        && shell.playback().load_generation() == generation
                    {
                        shell.dispatch_action_id("toggle_pause", window, cx);
                    }
                })),
        )
        .child(
            host_button(
                model,
                t,
                "wb-host-now-playing",
                loc.pick("回到画面", "Back to player"),
                true,
                WindowShell::show_workbench_playback,
            )
            .flex_none(),
        )
        .into_any_element()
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
            source_plugin_id: "provider".into(),
            source_id: "library".into(),
            source_installation_id: Some("install-a".into()),
            entry_key: None,
            is_folder: true,
        };
        let first = item.stable_key();
        item.source_installation_id = Some("install-b".into());
        let second = item.stable_key();
        assert_ne!(first, second);
        assert!(first.contains("install-a:provider:library"));
        assert!(second.contains("install-b:provider:library"));
        item.item_name = "相册".into();
        assert_eq!(second, item.stable_key());
        item.visit_id = Some(4);
        let fixed = item.stable_key();
        assert_ne!(second, fixed);
        item.visit_id = Some(5);
        assert_ne!(fixed, item.stable_key());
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
            pages: super::super::PageTarget::main(iris_api::v2::Id(1)),
            bundle: Arc::clone(&bundle),
            active_locale: "en".into(),
            tokens: ThemeTokens::resolve("graphite", None),
            fonts: crate::theme::ThemeFonts::builtin(),
            layout_direction: iris_api::LayoutDirection::Ltr,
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
        // Anonymous siblings need distinct host controls even inside one mount.
        for ctx in [&root_ctx, &slot_ctx] {
            let button = |path: &str| {
                let mut branch = ctx.clone();
                branch.pages.path = Some(path.into());
                branch.element_id("host-back", "pages")
            };
            assert_ne!(button("/0"), button("/1"));
            assert_eq!(button("/0"), button("/0"));
            assert_ne!(button("/page:one/0"), button("/page:two/0"));
        }
        let mut a = slot_ctx.clone();
        a.pages.path = Some("/0".into());
        a.pages.page_id = Some("detail".into());
        let mut b = a.clone();
        b.pages.path = Some("/1".into());
        assert_ne!(a.scoped_node_id("seek"), b.scoped_node_id("seek"));
        b.pages.path = a.pages.path.clone();
        b.pages.page_id = Some("player".into());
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
        mounted.pages.mount = Some(Rc::new(super::super::SlotMount {
            component: None,
            generation: 7,
            pages: Rc::downgrade(&pages),
            host_path: String::new(),
        }));
        let old = mounted.scoped_node_id("seek");
        Rc::make_mut(mounted.pages.mount.as_mut().unwrap()).generation = 70;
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
