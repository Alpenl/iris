//! Virtualized `List` and `Grid` catalog renderers for custom declarative workbenches.

use gpui::{
    AccessibleAction, AnyElement, Context, Entity, InteractiveElement, IntoElement, ParentElement,
    Role, SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder,
    px,
};
use iris_api::{SourceEntryKind, ViewBinding, ViewNode};
use iris_app::{CatalogPaginationError, CatalogVisit, CatalogVisitEntry};
use iris_core::locale::UiLocale;

use super::super::super::kit::vstack;
use super::super::super::{IrisWindow, WindowShell};
use super::super::ItemBindContext;
use super::{LayoutNodeCtx, host_button, render_view_node};
use crate::theme::ThemeTokens;

/// Collects media sources (live + static `source_summaries` for `Dormant` plugins) for `ViewBinding::MediaSources`.
fn collect_media_source_items(shell: &WindowShell) -> Vec<ItemBindContext> {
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

    shell
        .plugins()
        .browsable_media_sources()
        .into_iter()
        .map(|src| ItemBindContext {
            item_name: src.name.to_owned(),
            source_plugin_id: Some(src.plugin_id.to_owned()),
            source_id: Some(src.id.to_owned()),
            source_installation_id: inst_map.get(src.plugin_id).cloned(),
            visit_id: None,
            entry_key: None,
            is_folder: true,
        })
        .collect()
}

pub(super) fn catalog_item(visit: &CatalogVisit, row: &CatalogVisitEntry) -> ItemBindContext {
    ItemBindContext {
        item_name: row.entry.name.clone(),
        source_plugin_id: Some(visit.plugin_id.clone()),
        source_id: Some(visit.source_id.clone()),
        source_installation_id: Some(visit.provider_installation_id.clone()),
        visit_id: Some(visit.visit_id),
        entry_key: Some(row.key.clone()),
        is_folder: row.entry.kind == SourceEntryKind::Folder,
    }
}

pub(super) struct ListSpec<'a> {
    pub(super) id: &'a str,
    pub(super) bind: ViewBinding,
    pub(super) item_tpl: &'a ViewNode,
    pub(super) source: Option<&'a iris_api::CatalogSource>,
    pub(super) title: Option<&'a str>,
}

const LIST_GAP: f32 = 6.0;
const LIST_VIRTUALIZE_THRESHOLD: usize = 64;

pub(super) fn render_list(
    ctx: &LayoutNodeCtx<'_>,
    spec: &ListSpec<'_>,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let model = ctx.model;
    let t = ctx.rctx.tokens;
    let fixed_row_h = list_item_height(spec.item_tpl, ctx.allocated_w, t);
    let fixed = spec
        .source
        .and_then(|src| super::catalog::ensure_fixed(ctx, src, cx));
    let (
        total,
        start_idx,
        items,
        top_spacer_h,
        bottom_spacer_h,
        pinned_row_h,
        loc,
        list_scroll,
        visit_footer,
    ) = {
        let m = model.read(cx);
        let loc = m.ui_locale();
        let visit = (spec.bind == ViewBinding::SourceEntries)
            .then(|| {
                if spec.source.is_some() {
                    m.app.catalog_visits().visit(fixed?)
                } else {
                    ctx.rctx.page_target().visit(m)
                }
            })
            .flatten();
        let (scroll, _) = m.workbench_ui.collection_scroll(
            ctx.rctx.element_id("list", spec.id),
            visit.map(|v| v.visit_id),
            None,
            m.app.catalog_visits(),
        );
        let compute_window = |total: usize| -> (usize, usize, f32, f32, Option<f32>) {
            if total > LIST_VIRTUALIZE_THRESHOLD
                && let Some(row_h) = fixed_row_h
            {
                let stride = (row_h + LIST_GAP).max(1.0);
                let scroll_y = (-f32::from(scroll.offset().y)).max(0.0);
                let vis = ((ctx.allocated_h.max(120.0) / stride).ceil() as usize).clamp(1, 64);
                let prefetch = 8usize;
                let first = (scroll_y / stride).floor().max(0.0) as usize;
                let s = first.saturating_sub(prefetch).min(total);
                let e = (first + vis + prefetch).min(total);
                (
                    s,
                    e,
                    spacer_height(s, stride, LIST_GAP),
                    spacer_height(total.saturating_sub(e), stride, LIST_GAP),
                    Some(row_h),
                )
            } else {
                (0, total, 0.0, 0.0, None)
            }
        };
        match spec.bind {
            ViewBinding::MediaSources => {
                let all = collect_media_source_items(m);
                let total = all.len();
                let (s, e, top_h, bot_h, row_h) = compute_window(total);
                let slice = if s == 0 && e == total {
                    all
                } else {
                    all[s..e].to_vec()
                };
                (total, s, slice, top_h, bot_h, row_h, loc, scroll, None)
            }
            ViewBinding::SourceEntries => {
                let Some(visit) = visit else {
                    return div()
                        .id(ctx.rctx.element_id("list-empty", spec.id))
                        .flex_1()
                        .p(px(16.))
                        .text_size(t.text_sm)
                        .text_color(t.text_muted)
                        .child(loc.pick("暂无目录条目", "No catalog entries"))
                        .into_any_element();
                };
                let total = visit.entries.len();
                let (s, e, top_h, bot_h, row_h) = compute_window(total);
                let entries: Vec<ItemBindContext> = visit.entries[s..e]
                    .iter()
                    .map(|row| catalog_item(visit, row))
                    .collect();
                let footer = build_visit_footer_state(visit);
                (total, s, entries, top_h, bot_h, row_h, loc, scroll, footer)
            }
            _ => (0, 0, Vec::new(), 0.0, 0.0, None, loc, scroll, None),
        }
    };

    let item_alloc_h = pinned_row_h.unwrap_or(40.0);
    let mut rows: Vec<AnyElement> = Vec::with_capacity(items.len());
    for (offset, it) in items.iter().enumerate() {
        let idx = start_idx + offset;
        let stable_key = item_stable_key(spec.id, idx, it);
        let rendered_item = render_view_node(
            &ctx.with_item(Some(it), true, ctx.allocated_w, item_alloc_h),
            spec.item_tpl,
            window,
            cx,
        );
        rows.push(
            div()
                .id(stable_key)
                .w_full()
                .when_some(pinned_row_h, |d, h| d.h(px(h)))
                .flex_none()
                .role(Role::ListItem)
                .aria_position_in_set(idx + 1)
                .aria_size_of_set(total)
                .child(rendered_item)
                .into_any_element(),
        );
    }

    let footer_el =
        visit_footer.map(|st| render_visit_footer(model, ctx.rctx.page_target(), st, loc, t));

    div()
        .id(ctx.rctx.element_id("list", spec.id))
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .w_full()
        .max_h(px(ctx.allocated_h.max(120.0)))
        .overflow_y_scroll()
        .track_scroll(&list_scroll)
        .flex()
        .flex_col()
        .gap(px(LIST_GAP))
        .role(Role::List)
        .aria_label(spec.id.to_owned())
        .when(total == 0, |d| {
            if spec.bind == ViewBinding::MediaSources {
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
                        .children(
                            providers
                                .into_iter()
                                .enumerate()
                                .map(|(i, (pid, provider))| {
                                    let label =
                                        super::super::super::sidebar::format_add_provider_label(
                                            loc,
                                            provider.display_short_name(),
                                        );
                                    let cmd = provider.add_command_id;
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
                                }),
                        ),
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
        .when_some(spec.title, |d, title| d.child(title.to_owned()))
        .when(top_spacer_h > 0.5, |d| {
            d.child(div().w_full().flex_none().h(px(top_spacer_h)))
        })
        .children(rows)
        .when(bottom_spacer_h > 0.5, |d| {
            d.child(div().w_full().flex_none().h(px(bottom_spacer_h)))
        })
        .children(footer_el)
        .into_any_element()
}

pub(super) struct GridSpec<'a> {
    pub(super) max_rows: Option<u8>,
    pub(super) id: &'a str,
    pub(super) bind: ViewBinding,
    pub(super) min_column_width: f32,
    pub(super) gap: f32,
    pub(super) prefetch_rows: u8,
    pub(super) item_tpl: &'a ViewNode,
    pub(super) source: Option<&'a iris_api::CatalogSource>,
    pub(super) title: Option<&'a str>,
}

/// Virtualized `ViewNode::Grid` backed by [`iris_app::CatalogVisitManager`] and
/// [`iris_api::GridMetrics::compute`] (6 cols @ 1140px -> 3 cols @ 564px), stable 3-part
/// provenance keys, bounded stale-cursor `"继续加载"` prompt, and AccessKit list semantics.
pub(super) fn render_grid(
    ctx: &LayoutNodeCtx<'_>,
    spec: &GridSpec<'_>,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let model = ctx.model;
    let t = ctx.rctx.tokens;
    let safe_gap = if spec.gap.is_finite() && spec.gap >= 0.0 {
        spec.gap
    } else {
        8.0
    };
    let probe_metrics = iris_api::GridMetrics::compute(
        ctx.allocated_w,
        spec.min_column_width,
        safe_gap,
        1,
        spec.prefetch_rows,
    );
    let col_w = probe_metrics.column_width.max(48.0);
    let columns = probe_metrics.columns.max(1) as usize;
    let fixed = spec
        .source
        .and_then(|src| super::catalog::ensure_fixed(ctx, src, cx));
    let m = model.read(cx);
    let visit = (spec.bind == ViewBinding::SourceEntries)
        .then(|| {
            if spec.source.is_some() {
                m.app.catalog_visits().visit(fixed?)
            } else {
                ctx.rctx.page_target().visit(m)
            }
        })
        .flatten();
    let (grid_scroll, reflow_keep_focus) = m.workbench_ui.collection_scroll(
        ctx.rctx.element_id("grid", spec.id),
        visit.map(|v| v.visit_id),
        Some(columns),
        m.app.catalog_visits(),
    );
    let scroll_y = (-f32::from(grid_scroll.offset().y)).max(0.0);
    let card_h = poster_card_height(spec.item_tpl, col_w, t.text_sm)
        .unwrap_or_else(|| (col_w * 1.5 + 34.0).clamp(96.0, 460.0));
    let row_stride = (card_h + safe_gap).max(1.0);
    let visible_rows = ((ctx.allocated_h / row_stride).ceil() as u32).clamp(1, 32);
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
        if spec.bind != ViewBinding::SourceEntries {
            let sources = collect_media_source_items(m);
            let total = sources.len();
            let metrics = iris_api::GridMetrics::compute(
                ctx.allocated_w,
                spec.min_column_width,
                safe_gap,
                visible_rows,
                spec.prefetch_rows,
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
            let Some(visit) = visit else {
                return div()
                    .id(ctx.rctx.element_id("grid-empty", spec.id))
                    .flex_1()
                    .p(px(16.))
                    .text_size(t.text_sm)
                    .text_color(t.text_muted)
                    .child(loc.pick("正在加载目录或暂无条目…", "Loading catalog or no items…"))
                    .into_any_element();
            };
            let grid_win = visit.compute_grid_window(
                ctx.allocated_w,
                spec.min_column_width,
                safe_gap,
                visible_rows,
                spec.prefetch_rows,
                requested_first_row,
                reflow_keep_focus,
            );
            if reflow_keep_focus && grid_win.first_visible_row != requested_first_row {
                let target_y = -(grid_win.first_visible_row as f32 * row_stride);
                grid_scroll.set_offset(gpui::point(px(0.), px(target_y)));
            }
            let total = spec.max_rows.map_or(visit.entries.len(), |n| {
                visit.entries.len().min(n as usize * columns)
            });
            if total == 0 && spec.max_rows.is_some() && visit.error().is_none() {
                return div().into_any_element();
            }
            let (s, e) = if spec.max_rows.is_some() {
                (0, total)
            } else {
                grid_win.visible_range
            };
            let slice: Vec<ItemBindContext> = visit.entries[s..e]
                .iter()
                .map(|row| catalog_item(visit, row))
                .collect();
            (
                grid_win.metrics.columns.max(1) as usize,
                grid_win.metrics.column_width,
                total,
                s,
                slice,
                visit.selected_entry_id.clone(),
                build_visit_footer_state(visit)
                    .filter(|_| spec.max_rows.is_none() || visit.error().is_some()),
                loc,
            )
        }
    };

    // Virtualization top & bottom spacers so GPUI only mounts `visible_range` cards.
    let start_row = start_idx / columns;
    let empty_result = total_items == 0 && visit.is_some_and(|v| v.is_exhausted());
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
    let top_spacer_h = spacer_height(start_row, row_stride, safe_gap);
    let bottom_spacer_h = spacer_height(
        total_rows.saturating_sub(rendered_end_row),
        row_stride,
        safe_gap,
    );

    // Group materialized slice into rows of `columns` width.
    let mut row_elements: Vec<AnyElement> = Vec::new();
    for (chunk_idx, chunk) in visible_items.chunks(columns).enumerate() {
        let mut cells: Vec<AnyElement> = Vec::with_capacity(chunk.len());
        for (col_idx, it) in chunk.iter().enumerate() {
            let abs_idx = start_idx + chunk_idx * columns + col_idx;
            let stable_key = item_stable_key(spec.id, abs_idx, it);
            let is_selected = selected_key.is_some() && it.entry_key == selected_key;
            let card = render_view_node(
                &ctx.with_item(Some(it), true, column_width, card_h),
                spec.item_tpl,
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
        let dir = ctx.rctx.layout_direction;
        let cells = super::super::bidi::mirror_horizontal_items(dir, cells);
        row_elements.push(
            div()
                .w_full()
                .flex_none()
                .flex()
                .flex_row()
                .when(dir.is_rtl(), |r| r.justify_end())
                .gap(px(safe_gap))
                .children(cells)
                .into_any_element(),
        );
    }

    let footer_el =
        visit_footer.map(|st| render_visit_footer(model, ctx.rctx.page_target(), st, loc, t));

    let grid = div()
        .id(ctx.rctx.element_id("grid", spec.id))
        .min_w(px(0.))
        .w_full()
        // A capped grid is a section of the outer scrolling page. Its title
        // and actual rows must reserve their full height before the next one.
        .when_some(spec.max_rows, |d, _| d.flex_none())
        .when(spec.max_rows.is_none(), |d| {
            d.flex_1()
                .min_h_0()
                .max_h(px(ctx.allocated_h.max(120.0)))
                .overflow_y_scroll()
                .track_scroll(&grid_scroll)
        })
        .flex()
        .flex_col()
        .gap(px(safe_gap))
        .role(Role::List)
        .aria_label(spec.id.to_owned())
        .when(top_spacer_h > 0.5, |d| {
            d.child(div().w_full().flex_none().h(px(top_spacer_h)))
        })
        .when(empty_result, |d| d.child(loc.pick("无结果", "No results")))
        .children(row_elements)
        .when(bottom_spacer_h > 0.5, |d| {
            d.child(div().w_full().flex_none().h(px(bottom_spacer_h)))
        })
        .children(footer_el);
    if let Some(title) = spec.title.filter(|_| total_items > 0) {
        div()
            .flex()
            .flex_col()
            .when_some(spec.max_rows, |d, _| d.flex_none())
            .when(spec.max_rows.is_none(), |d| d.min_h_0().flex_1())
            .w_full()
            .child(title.to_owned())
            .child(grid)
            .into_any_element()
    } else {
        grid.into_any_element()
    }
}

struct VisitFooterState {
    visit_id: u64,
    next_cursor: Option<String>,
    show_load_more: bool,
    error: Option<CatalogPaginationError>,
}

fn build_visit_footer_state(visit: &iris_app::CatalogVisit) -> Option<VisitFooterState> {
    let show_load_more = visit.should_show_load_more_prompt()
        || (!visit.is_exhausted() && visit.next_cursor().is_some());
    if !show_load_more && visit.error().is_none() {
        return None;
    }
    Some(VisitFooterState {
        visit_id: visit.visit_id,
        next_cursor: visit.next_cursor().map(str::to_owned),
        show_load_more,
        error: visit.error().cloned(),
    })
}

fn render_visit_footer(
    model: &Entity<WindowShell>,
    pages: super::super::PageTarget,
    st: VisitFooterState,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    let activate = move |shell: &mut WindowShell, vid: u64| {
        pages
            .visit(shell)
            .is_some_and(|visit| visit.visit_id == vid)
            && shell.app.catalog_visits_mut().activate_visit(vid)
            || shell
                .app
                .catalog_visits()
                .visit(vid)
                .is_some_and(|v| v.fixed.is_some())
    };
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
                            if !activate(shell, vid) {
                                return;
                            }
                            shell.app.catalog_visits_mut().retry_visit(vid);
                            shell.browse_workbench_visit(vid, None, cx);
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
        let activate_a11y = activate.clone();
        let vid = st.visit_id;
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
                        if !activate(shell, vid) {
                            return;
                        }
                        shell.browse_workbench_visit(vid, Some(cursor.clone()), cx);
                    });
                })
                .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
                    let _ = weak_a11y.update(cx, |shell, cx| {
                        if !activate_a11y(shell, vid) {
                            return;
                        }
                        shell.browse_workbench_visit(vid, Some(cur2.clone()), cx);
                    });
                })
                .child(label),
        );
    }
    wrap.into_any_element()
}

pub(super) fn item_stable_key(
    container_id: &str,
    idx: usize,
    it: &ItemBindContext,
) -> SharedString {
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

fn poster_card_height(node: &ViewNode, width: f32, text_size: gpui::Pixels) -> Option<f32> {
    match node {
        ViewNode::Button {
            image: Some(image),
            label,
            subtitle,
            shape: None,
            ..
        } => {
            let caption = if label.is_some() {
                super::flow::caption_height(text_size)
            } else {
                0.0
            };
            Some(
                super::flow::poster_height(width, image.aspect)
                    + caption
                    + if subtitle.is_some() {
                        super::flow::caption_height(text_size)
                    } else {
                        0.
                    }
                    + 2.0,
            )
        }
        ViewNode::Flow { children, .. } => children
            .iter()
            .find_map(|n| poster_card_height(n, width, text_size)),
        _ => None,
    }
}

fn list_item_height(node: &ViewNode, width: f32, t: ThemeTokens) -> Option<f32> {
    use iris_api::{ButtonShape, FlowDirection};
    match node {
        ViewNode::Button { image: Some(_), .. } => poster_card_height(node, width, t.text_sm),
        ViewNode::Button {
            image: None,
            shape: Some(ButtonShape::Rect { height, .. }),
            ..
        } => Some(*height),
        ViewNode::Button {
            image: None,
            shape: Some(ButtonShape::Circle { radius, .. }),
            ..
        } => Some(*radius * 2.0),
        ViewNode::Button {
            image: None,
            shape: None,
            icon,
            ..
        } => {
            let content_h =
                (f32::from(t.text_sm) * 1.5)
                    .ceil()
                    .max(if icon.is_some() { 15.0 } else { 0.0 });
            Some(content_h + 14.0)
        }
        ViewNode::Text { font_size, .. } => {
            let sz = font_size.unwrap_or(14.0);
            Some((sz * 1.5).ceil())
        }
        ViewNode::Flow {
            direction,
            compact_below,
            gap,
            padding,
            children,
            ..
        } => {
            let pad = padding.unwrap_or(0.0).max(0.0);
            let inner_w = (width - pad * 2.0).max(48.0);
            let eff_dir = if compact_below.is_some_and(|bp| width < bp) {
                FlowDirection::Column
            } else {
                *direction
            };
            let mut heights = Vec::with_capacity(children.len());
            for child in children {
                heights.push(list_item_height(child, inner_w, t)?);
            }
            match eff_dir {
                FlowDirection::Row => Some(pad * 2.0 + heights.into_iter().fold(0.0_f32, f32::max)),
                FlowDirection::Column => {
                    let g = gap.unwrap_or(0.0).max(0.0);
                    let gaps = g * children.len().saturating_sub(1) as f32;
                    Some(pad * 2.0 + heights.into_iter().sum::<f32>() + gaps)
                }
            }
        }
        _ => None,
    }
}

// GPUI inserts one gap between a spacer and the adjacent mounted row.
fn spacer_height(rows: usize, stride: f32, gap: f32) -> f32 {
    (rows as f32 * stride - gap).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_poster_extent_is_constant_across_500_items() {
        let gap = 8.0;
        for (width, poster) in [(180., 270.), (420., 380.)] {
            let actual = super::super::flow::poster_height(width, None);
            assert_eq!(actual, poster);
            let height = actual + 2. * super::super::flow::caption_height(px(14.)) + 2.;
            let stride = height + gap;
            for first in 0..=495 {
                let after = 500 - first - 5;
                let top = spacer_height(first, stride, gap);
                let bottom = spacer_height(after, stride, gap);
                let gaps = 4 + usize::from(first > 0) + usize::from(after > 0);
                assert_eq!(
                    top + bottom + 5. * height + gaps as f32 * gap,
                    500. * stride - gap
                );
            }
        }
    }
}
