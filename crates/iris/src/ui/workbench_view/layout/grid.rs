//! Virtualized `List` and `Grid` catalog renderers for custom declarative workbenches.

use gpui::{
    AnyElement, Context, Entity, InteractiveElement, IntoElement, ParentElement, Role,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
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

fn resolve_collection_visit_and_scroll(
    ctx: &LayoutNodeCtx<'_>,
    kind: &'static str,
    id: &str,
    bind: ViewBinding,
    source: Option<&iris_api::CatalogSource>,
    columns: Option<usize>,
    cx: &mut Context<IrisWindow>,
) -> (Option<u64>, ScrollHandle, bool) {
    let fixed = source.and_then(|src| super::catalog::ensure_fixed(ctx, src, cx));
    let m = ctx.model.read(cx);
    let visit_id = (bind == ViewBinding::SourceEntries)
        .then(|| {
            if source.is_some() {
                m.plugins().catalog_visits.visit(fixed?).map(|v| v.visit_id)
            } else {
                ctx.rctx.page_target().visit(m).map(|v| v.visit_id)
            }
        })
        .flatten();
    let (scroll, reflow_keep_focus) = m.workbench_ui.collection_scroll(
        ctx.rctx.element_id(kind, id),
        visit_id,
        columns,
        &m.plugins().catalog_visits,
    );
    (visit_id, scroll, reflow_keep_focus)
}

const LIST_GAP: f32 = 6.0;
const LIST_VIRTUALIZE_THRESHOLD: usize = 64;

fn list_window(total: usize, stride: f32, height: f32, scroll_y: f32) -> std::ops::Range<usize> {
    const PREFETCH: usize = 8;
    // A shorter collection or a taller viewport can leave the old scroll offset past the end.
    let max_y = (spacer_height(total, stride, LIST_GAP) - height).max(0.0);
    let top = scroll_y.max(0.0).min(max_y);
    let first = (top / stride).floor() as usize;
    let end = ((top + height) / stride).ceil() as usize;
    first.saturating_sub(PREFETCH)..end.saturating_add(PREFETCH).min(total)
}

pub(super) fn render_list(
    ctx: &LayoutNodeCtx<'_>,
    node: &ViewNode,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let ViewNode::List {
        id,
        source,
        title,
        bind,
        item: item_tpl,
    } = node
    else {
        return div().into_any_element();
    };
    let bind = *bind;
    let model = ctx.model;
    let t = ctx.rctx.tokens;
    let height = ctx.allocated_h.max(120.0);
    let fixed_row_h = list_item_height(item_tpl, ctx.allocated_w, t);
    let (visit_id, list_scroll, _) =
        resolve_collection_visit_and_scroll(ctx, "list", id, bind, source.as_ref(), None, cx);
    let (total, start_idx, items, top_spacer_h, bottom_spacer_h, pinned_row_h, loc, visit_footer) = {
        let m = model.read(cx);
        let loc = m.ui_locale();
        let visit = visit_id.and_then(|vid| m.plugins().catalog_visits.visit(vid));
        let compute_window = |total: usize| -> (usize, usize, f32, f32, Option<f32>) {
            if total > LIST_VIRTUALIZE_THRESHOLD
                && let Some(row_h) = fixed_row_h
            {
                let stride = (row_h + LIST_GAP).max(1.0);
                let range = list_window(total, stride, height, -f32::from(list_scroll.offset().y));
                (
                    range.start,
                    range.end,
                    spacer_height(range.start, stride, LIST_GAP),
                    spacer_height(total - range.end, stride, LIST_GAP),
                    Some(row_h),
                )
            } else {
                (0, total, 0.0, 0.0, None)
            }
        };
        match bind {
            ViewBinding::MediaSources => {
                let all = collect_media_source_items(m);
                let total = all.len();
                let (s, e, top_h, bot_h, row_h) = compute_window(total);
                let slice = if s == 0 && e == total {
                    all
                } else {
                    all[s..e].to_vec()
                };
                (total, s, slice, top_h, bot_h, row_h, loc, None)
            }
            ViewBinding::SourceEntries => {
                let Some(visit) = visit else {
                    return div()
                        .id(ctx.rctx.element_id("list-empty", id))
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
                (total, s, entries, top_h, bot_h, row_h, loc, footer)
            }
            _ => (0, 0, Vec::new(), 0.0, 0.0, None, loc, None),
        }
    };

    let item_alloc_h = pinned_row_h.unwrap_or(height);
    let mut rows: Vec<AnyElement> = Vec::with_capacity(items.len());
    for (offset, it) in items.iter().enumerate() {
        let idx = start_idx + offset;
        let stable_key = item_stable_key(id, idx, it);
        let rendered_item = render_view_node(
            &ctx.with_item(Some(it), true, ctx.allocated_w, item_alloc_h),
            item_tpl,
            window,
            cx,
        );
        rows.push(
            div()
                .id(stable_key)
                .w_full()
                .when_some(pinned_row_h, |d, h| d.h(px(h)).overflow_hidden())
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
        .id(ctx.rctx.element_id("list", id))
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .w_full()
        .max_h(px(height))
        .overflow_y_scroll()
        .track_scroll(&list_scroll)
        .flex()
        .flex_col()
        .gap(px(LIST_GAP))
        .role(Role::List)
        .aria_label(id.clone())
        .when(total == 0, |d| {
            if bind == ViewBinding::MediaSources {
                let providers = model.read(cx).plugins().window().source_providers();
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
        .when_some(title.as_deref(), |d, title| d.child(title.to_owned()))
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

/// Virtualized `ViewNode::Grid` backed by [`iris_app::CatalogVisitManager`] and
/// [`iris_api::GridMetrics::compute`] (6 cols @ 1140px -> 3 cols @ 564px), stable 3-part
/// provenance keys, bounded stale-cursor `"继续加载"` prompt, and AccessKit list semantics.
pub(super) fn render_grid(
    ctx: &LayoutNodeCtx<'_>,
    node: &ViewNode,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let ViewNode::Grid {
        id,
        source,
        title,
        max_rows,
        bind,
        min_column_width,
        gap,
        prefetch_rows,
        item: item_tpl,
    } = node
    else {
        return div().into_any_element();
    };
    let (bind, max_rows, min_column_width) = (*bind, *max_rows, *min_column_width);
    let prefetch_rows = prefetch_rows.unwrap_or(1);
    let model = ctx.model;
    let t = ctx.rctx.tokens;
    let safe_gap = if gap.is_finite() && *gap >= 0.0 {
        *gap
    } else {
        8.0
    };
    let probe_metrics = iris_api::GridMetrics::compute(
        ctx.allocated_w,
        min_column_width,
        safe_gap,
        1,
        prefetch_rows,
    );
    let col_w = probe_metrics.column_width.max(48.0);
    let columns = probe_metrics.columns.max(1) as usize;
    let (visit_id, grid_scroll, reflow_keep_focus) = resolve_collection_visit_and_scroll(
        ctx,
        "grid",
        id,
        bind,
        source.as_ref(),
        Some(columns),
        cx,
    );
    let scroll_y = (-f32::from(grid_scroll.offset().y)).max(0.0);
    let card_h = poster_card_height(item_tpl, col_w, t.text_sm)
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
        empty_result,
        loc,
    ) = {
        let m = model.read(cx);
        let loc = m.ui_locale();
        let visit = visit_id.and_then(|vid| m.plugins().catalog_visits.visit(vid));
        if bind != ViewBinding::SourceEntries {
            let sources = collect_media_source_items(m);
            let total = sources.len();
            let metrics = iris_api::GridMetrics::compute(
                ctx.allocated_w,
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
                false,
                loc,
            )
        } else {
            let Some(visit) = visit else {
                return div()
                    .id(ctx.rctx.element_id("grid-empty", id))
                    .flex_1()
                    .p(px(16.))
                    .text_size(t.text_sm)
                    .text_color(t.text_muted)
                    .child(loc.pick("正在加载目录或暂无条目…", "Loading catalog or no items…"))
                    .into_any_element();
            };
            let grid_win = visit.compute_grid_window(
                ctx.allocated_w,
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
            let total = max_rows.map_or(visit.entries.len(), |n| {
                visit.entries.len().min(n as usize * columns)
            });
            if total == 0 && max_rows.is_some() && visit.error().is_none() {
                return div().into_any_element();
            }
            let (s, e) = if max_rows.is_some() {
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
                    .filter(|_| max_rows.is_none() || visit.error().is_some()),
                total == 0 && visit.is_exhausted(),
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
            let stable_key = item_stable_key(id, abs_idx, it);
            let is_selected = selected_key.is_some() && it.entry_key == selected_key;
            let card = render_view_node(
                &ctx.with_item(Some(it), true, column_width, card_h),
                item_tpl,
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
        .id(ctx.rctx.element_id("grid", id))
        .min_w(px(0.))
        .w_full()
        // A capped grid is a section of the outer scrolling page. Its title
        // and actual rows must reserve their full height before the next one.
        .when_some(max_rows, |d, _| d.flex_none())
        .when(max_rows.is_none(), |d| {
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
        .aria_label(id.clone())
        .when(top_spacer_h > 0.5, |d| {
            d.child(div().w_full().flex_none().h(px(top_spacer_h)))
        })
        .when(empty_result, |d| d.child(loc.pick("无结果", "No results")))
        .children(row_elements)
        .when(bottom_spacer_h > 0.5, |d| {
            d.child(div().w_full().flex_none().h(px(bottom_spacer_h)))
        })
        .children(footer_el);
    if let Some(title) = title.as_deref().filter(|_| total_items > 0) {
        div()
            .flex()
            .flex_col()
            .when_some(max_rows, |d, _| d.flex_none())
            .when(max_rows.is_none(), |d| d.min_h_0().flex_1())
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
            && shell.app.plugins_mut().catalog_visits.activate_visit(vid)
            || shell
                .plugins()
                .catalog_visits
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
        let vid = st.visit_id;
        wrap = wrap
            .child(div().text_size(t.text_xs).text_color(t.danger).child(msg))
            .child(host_button(
                model,
                t,
                SharedString::from(format!("wb-visit-retry-{vid}")),
                loc.pick("重试", "Retry"),
                true,
                move |shell, _, cx| {
                    if !activate(shell, vid) {
                        return;
                    }
                    shell.app.plugins_mut().catalog_visits.retry_visit(vid);
                    shell.browse_workbench_visit(vid, None, cx);
                },
            ));
    } else if st.show_load_more
        && let Some(cursor) = st.next_cursor
    {
        let vid = st.visit_id;
        wrap = wrap.child(
            host_button(
                model,
                t,
                SharedString::from(format!("wb-visit-load-more-{vid}")),
                loc.pick("继续加载", "Load More"),
                true,
                move |shell, _, cx| {
                    if !activate(shell, vid) {
                        return;
                    }
                    shell.browse_workbench_visit(vid, Some(cursor.clone()), cx);
                },
            )
            .px(px(14.))
            .h(px(28.))
            .border_color(t.line_strong)
            .text_size(t.text_sm),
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
        // Text and auto-sized button labels wrap after binding and localization.
        ViewNode::Text { .. } | ViewNode::Button { .. } => None,
        ViewNode::Flow {
            direction,
            compact_below,
            gap,
            padding,
            padding_start,
            padding_end,
            children,
            ..
        } => {
            let pad = padding
                .filter(|v| v.is_finite())
                .map_or(0.0, |v| v.max(0.0));
            let (pad_left, pad_right) = super::super::bidi::resolve_horizontal_padding(
                iris_api::LayoutDirection::Ltr,
                pad,
                *padding_start,
                *padding_end,
            );
            let inner_w = (width - pad_left - pad_right).max(1.0);
            let g = gap.filter(|v| v.is_finite()).map_or(0.0, |v| v.max(0.0));
            let eff_dir = super::flow::effective_flow_direction(*direction, *compact_below, width);
            if children.is_empty() {
                return Some(pad * 2.0);
            }
            match eff_dir {
                FlowDirection::Row => {
                    let count = children.len() as f32;
                    let gaps = g * children.len().saturating_sub(1) as f32;
                    if count * 80.0 + gaps > inner_w {
                        return None;
                    }
                    let child_w = ((inner_w - gaps) / count).max(80.0);
                    let mut max_h = 0.0_f32;
                    for child in children {
                        max_h = max_h.max(list_item_height(child, child_w, t)?);
                    }
                    Some(pad * 2.0 + max_h)
                }
                FlowDirection::Column => {
                    let gaps = g * children.len().saturating_sub(1) as f32;
                    let mut sum_h = 0.0_f32;
                    for child in children {
                        sum_h += list_item_height(child, inner_w, t)?;
                    }
                    Some(pad * 2.0 + sum_h + gaps)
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
    fn list_window_covers_tall_viewports_partial_rows_and_stale_offsets() {
        let stride = 21.0 + LIST_GAP;
        assert_eq!(list_window(200, stride, 2160., 0.), 0..88);
        assert_eq!(list_window(200, stride, 2160., 270.5), 2..99);
        assert_eq!(list_window(200, stride, 900., 0.), 0..42);
        assert_eq!(list_window(200, stride, 2160., 10_000.), 111..200);
        assert_eq!(list_window(65, stride, 2160., 10_000.), 0..65);
    }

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

    #[test]
    fn list_item_height_row_uses_per_child_width_and_rejects_wrapping_or_multiline() {
        use iris_api::{FlowDirection, ImageBindSpec, TextSpec, ViewAction};

        let t = ThemeTokens::resolve("graphite", None);
        let poster_btn = |id: &str| ViewNode::Button {
            id: id.into(),
            source: None,
            folder_target: None,
            subtitle: None,
            badge: None,
            show_progress: false,
            action: ViewAction::OpenEntry,
            target: None,
            label: Some(TextSpec {
                bind: Some(ViewBinding::ItemName),
                value: None,
                message_key: None,
            }),
            image: Some(ImageBindSpec {
                bind: ViewBinding::ItemThumbnail,
                aspect: None,
            }),
            shape: None,
            fill: None,
            foreground: None,
            icon: None,
        };
        let two_card_row = ViewNode::Flow {
            id: None,
            direction: FlowDirection::Row,
            layout_direction: None,
            align: None,
            compact_below: Some(f32::INFINITY), // non-finite breakpoint must not force Column
            gap: Some(20.0),
            padding: Some(10.0),
            padding_start: Some(15.0),
            padding_end: Some(25.0),
            background: None,
            children: vec![poster_btn("a"), poster_btn("b")],
        };

        // inner_w = 440 - (15 + 25) = 400; child_w = (400 - 20) / 2 = 190 (NOT full inner_w 400).
        let expected_child = poster_card_height(&poster_btn("a"), 190.0, t.text_sm).unwrap();
        let wrong_full_width = poster_card_height(&poster_btn("a"), 400.0, t.text_sm).unwrap();
        assert_ne!(expected_child, wrong_full_width);
        assert_eq!(
            list_item_height(&two_card_row, 440.0, t),
            Some(20.0 + expected_child)
        );

        // When 2 * 80 + 20 = 180 > inner_w (200 - 40 = 160), row wraps onto multiple lines -> None.
        assert_eq!(list_item_height(&two_card_row, 200.0, t), None);

        let text = |value, bind| ViewNode::Text {
            id: None,
            bind,
            value,
            message_key: None,
            format: None,
            center: None,
            foreground: None,
            font_size: Some(14.0),
        };
        for node in [
            text(Some("line 1\nline 2".into()), None),
            text(
                Some("第二十四集 海边小镇上的最后一趟火车 从起点到终点的特别篇".into()),
                None,
            ),
            text(None, Some(ViewBinding::ItemName)),
        ] {
            assert_eq!(list_item_height(&node, 160.0, t), None);
        }
        let mut button = poster_btn("label");
        if let ViewNode::Button { image, .. } = &mut button {
            *image = None;
        }
        assert_eq!(list_item_height(&button, 160.0, t), None);
    }
}
