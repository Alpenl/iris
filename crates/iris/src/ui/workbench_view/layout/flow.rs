//! `Flow`, `Pages`, `Button`, and `Text` layout renderers for custom declarative workbenches.

use gpui::{
    AccessibleAction, AnyElement, App, Bounds, Context, Entity, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseUpEvent, ObjectFit, ParentElement, Pixels,
    Role, SharedString, StatefulInteractiveElement, Styled, StyledImage, Window, div, fill, img,
    point, prelude::FluentBuilder, px, svg,
};
use iris_api::{
    ButtonShape, Color, FlowDirection, ImageBindSpec, TextFormat, TextSpec, ViewAction,
    ViewBinding, ViewNode,
};
use iris_app::ButtonReleaseOutcome;

use super::super::super::kit::{IconSize, ellipsis_text, hstack, icon as kit_icon};
use super::super::super::views::model_listener;
use super::super::super::{IrisWindow, TitlebarState, WindowShell};
use super::super::{
    ItemBindContext, WorkbenchRenderCtx, compute_button_meaning, resolve_button_icon_uri,
    resolve_localized_text, resolve_view_color,
};
use super::{LayoutNodeCtx, host_button, render_empty_workbench_fallback, render_view_node};
use crate::assets::Icon;
use crate::theme::ThemeFonts;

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

pub(super) struct FlowSpec<'a> {
    pub(super) id: Option<&'a str>,
    pub(super) direction: FlowDirection,
    pub(super) compact_below: Option<f32>,
    pub(super) gap: f32,
    pub(super) padding: f32,
    pub(super) background: Option<&'a Color>,
    pub(super) children: &'a [ViewNode],
}

pub(super) fn render_flow(
    ctx: &LayoutNodeCtx<'_>,
    spec: &FlowSpec<'_>,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let t = ctx.rctx.tokens;
    let eff_dir = effective_flow_direction(spec.direction, spec.compact_below, ctx.allocated_w);
    let pad = spec.padding.max(0.0);
    let g = spec.gap.max(0.0);
    let inner_w = (ctx.allocated_w - pad * 2.0).max(1.0);
    let inner_h = (ctx.allocated_h - pad * 2.0).max(1.0);
    let bg = spec
        .background
        .map(|c| resolve_view_color(Some(c), t.window_bg, t));
    let has_flex_child = spec.children.iter().any(|c| {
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
            ctx.rctx.workbench_instance_id.0,
            spec.id.unwrap_or("flow")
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
        let shell = ctx.model.read(cx);
        let page = shell
            .app
            .active_custom_workbench()
            .and_then(|wb| wb.pages.current_page_id());
        let has_video = spec.children.iter().any(|child| {
            super::super::active_subtree_contains(child, page, &|node| {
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

    if has_flex_child || ctx.fill_parent {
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
        container = container.max_h(px(ctx.allocated_h)).overflow_y_scroll();
    }

    let count = spec.children.len().max(1) as f32;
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
            if spec
                .children
                .iter()
                .any(|child| matches!(child, ViewNode::Viewport { .. }))
            {
                available / count
            } else {
                available
            }
        }
    };

    let rendered: Vec<AnyElement> = spec
        .children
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
            render_view_node(&ctx.child(false, cw, ch), child, window, cx)
        })
        .collect();

    container.children(rendered).into_any_element()
}

pub(super) struct PagesSpec<'a> {
    pub(super) id: Option<&'a str>,
    pub(super) start: &'a str,
    pub(super) children: &'a [ViewNode],
}

pub(super) fn render_pages(
    ctx: &LayoutNodeCtx<'_>,
    spec: &PagesSpec<'_>,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let model = ctx.model;
    let t = ctx.rctx.tokens;
    let (active_page_id, can_back, can_fwd, loc, visit_tabs) = {
        let m = model.read(cx);
        let active_id = m
            .app
            .active_custom_workbench()
            .and_then(|wb| wb.pages.current_page_id())
            .unwrap_or(spec.start)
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

    let page_node = spec
        .children
        .iter()
        .find(|c| c.id() == Some(active_page_id.as_str()))
        .or_else(|| spec.children.iter().find(|c| c.id() == Some(spec.start)))
        .or_else(|| spec.children.first());

    let page_h = (ctx.allocated_h - host_bar_h).max(1.0);
    let page_content = match page_node {
        Some(node) => render_view_node(
            &ctx.with_item(None, true, ctx.allocated_w, page_h),
            node,
            window,
            cx,
        ),
        None => render_empty_workbench_fallback(model, t, cx),
    };

    div()
        .id(SharedString::from(format!(
            "wb-pages-{}-{}",
            ctx.rctx.workbench_instance_id.0,
            spec.id.unwrap_or("pages")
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

pub(super) struct FlowButtonSpec<'a> {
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
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let model = ctx.model;
    let rctx = ctx.rctx;
    let item = ctx.item;
    let t = rctx.tokens;
    let wb_id = rctx.workbench_instance_id;
    let (label_text, icon_uri, disabled, thumb_img, need_thumb_fetch) = {
        let shell = model.read(cx);
        let text = spec
            .label
            .map(|label_spec| resolve_localized_text(shell, rctx, label_spec, item, None))
            .unwrap_or_default();
        let ic = spec
            .icon
            .and_then(|ic| resolve_button_icon_uri(shell, rctx, ic, spec.action));
        let is_disabled = match spec.action {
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
        let (thumb, need_fetch) = if spec.image.is_some()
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
        spec.node_id.to_owned()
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
    let elem_id = SharedString::from(format!(
        "wb-btn-{}-{}{item_key_suffix}",
        wb_id.0, spec.node_id
    ));

    let mut btn = div()
        .id(elem_id)
        .border_1()
        .border_color(if spec.fill.is_some() { bg } else { t.line })
        .bg(bg)
        .text_color(fg)
        .role(Role::Button)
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
        let aspect = image_spec
            .aspect
            .filter(|[w, h]| *w > 0 && *h > 0)
            .map_or(1.5, |[w, h]| (h as f32) / (w as f32));
        let poster_w = ctx.allocated_w.clamp(64.0, 360.0);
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
        btn = attach_flow_button_handlers(btn, model, rctx, spec, item);
    }

    btn.into_any_element()
}

fn attach_flow_button_handlers(
    btn: gpui::Stateful<gpui::Div>,
    model: &Entity<WindowShell>,
    rctx: &WorkbenchRenderCtx,
    spec: &FlowButtonSpec<'_>,
    item: Option<&ItemBindContext>,
) -> gpui::Stateful<gpui::Div> {
    let t = rctx.tokens;
    let wb_id = rctx.workbench_instance_id;
    let action = spec.action;
    let id_down = spec.node_id.to_owned();
    let id_up = spec.node_id.to_owned();
    let target_down = spec.target.map(str::to_owned);
    let target_up = spec.target.map(str::to_owned);
    let target_key = spec.target.map(str::to_owned);
    let target_a11y = spec.target.map(str::to_owned);
    let item_down = item.cloned();
    let item_up = item.cloned();
    let item_key = item.cloned();
    let item_a11y = item.cloned();
    let weak_a11y = model.downgrade();

    btn.cursor_pointer()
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
        ))
}

pub(super) struct TextNodeSpec<'a> {
    pub(super) id: Option<&'a str>,
    pub(super) bind: Option<ViewBinding>,
    pub(super) value: Option<&'a str>,
    pub(super) message_key: Option<&'a str>,
    pub(super) format: Option<TextFormat>,
    pub(super) foreground: Option<&'a Color>,
    pub(super) font_size: Option<f32>,
}

pub(super) fn render_text_node(
    ctx: &LayoutNodeCtx<'_>,
    spec: &TextNodeSpec<'_>,
    cx: &App,
) -> AnyElement {
    let t = ctx.rctx.tokens;
    let shell = ctx.model.read(cx);
    let text_spec = TextSpec {
        bind: spec.bind,
        value: spec.value.map(str::to_owned),
        message_key: spec.message_key.map(str::to_owned),
    };
    let text = resolve_localized_text(shell, ctx.rctx, &text_spec, ctx.item, spec.format);
    let fg = resolve_view_color(spec.foreground, t.text, t);
    let sz = spec.font_size.unwrap_or(14.0);
    let mut el = div()
        .id(SharedString::from(format!(
            "wb-text-{}-{}",
            ctx.rctx.workbench_instance_id.0,
            spec.id.unwrap_or("t")
        )))
        .min_w(px(0.))
        .text_size(px(sz))
        .text_color(fg);
    if matches!(
        spec.format,
        Some(TextFormat::Time | TextFormat::Speed | TextFormat::Percent)
    ) {
        el = el.font_family(ThemeFonts::of(cx).mono);
    }
    el.child(text).into_any_element()
}
