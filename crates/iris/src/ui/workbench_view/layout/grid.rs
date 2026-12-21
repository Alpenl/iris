//! Virtualized `List` and `Grid` catalog renderers for custom declarative workbenches.

use gpui::{
    AccessibleAction, AnyElement, Context, Entity, InteractiveElement, IntoElement, ParentElement,
    Role, SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder,
    px,
};
use iris_api::{ImageBindSpec, SourceEntryKind, ViewBinding, ViewNode};
use iris_app::CatalogPaginationError;
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;

use super::super::super::kit::vstack;
use super::super::super::{IrisWindow, WindowShell};
use super::super::ItemBindContext;
use super::{LayoutNodeCtx, host_button, render_view_node};
use crate::theme::ThemeTokens;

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

pub(super) struct ListSpec<'a> {
    pub(super) id: &'a str,
    pub(super) bind: ViewBinding,
    pub(super) item_tpl: &'a ViewNode,
}

pub(super) fn render_list(
    ctx: &LayoutNodeCtx<'_>,
    spec: &ListSpec<'_>,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let model = ctx.model;
    let t = ctx.rctx.tokens;
    let (items, loc, list_scroll, visit_footer) = {
        let m = model.read(cx);
        let loc = m.ui_locale();
        let scroll = m.workbench_ui.list_scroll.clone();
        match spec.bind {
            ViewBinding::MediaSources => (collect_media_source_items(m), loc, scroll, None),
            ViewBinding::SourceEntries => {
                let Some(visit) = m.app.catalog_visits().active_visit() else {
                    return div()
                        .id(SharedString::from(format!("wb-list-empty-{}", spec.id)))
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
        let stable_key = item_stable_key(spec.id, idx, it);
        let rendered_item = render_view_node(
            &ctx.with_item(Some(it), true, ctx.allocated_w, 40.0),
            spec.item_tpl,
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
            "wb-list-{}-{}",
            ctx.rctx.workbench_instance_id.0, spec.id
        )))
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .w_full()
        .max_h(px(ctx.allocated_h.max(120.0)))
        .overflow_y_scroll()
        .track_scroll(&list_scroll)
        .flex()
        .flex_col()
        .gap(px(6.))
        .role(Role::List)
        .aria_label(spec.id.to_owned())
        .when(rows.is_empty(), |d| {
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
        .children(rows)
        .children(footer_el)
        .into_any_element()
}

pub(super) struct GridSpec<'a> {
    pub(super) id: &'a str,
    pub(super) bind: ViewBinding,
    pub(super) min_column_width: f32,
    pub(super) gap: f32,
    pub(super) prefetch_rows: u8,
    pub(super) item_tpl: &'a ViewNode,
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
    let grid_scroll = model.read(cx).workbench_ui.grid_scroll.clone();
    let scroll_y = (-f32::from(grid_scroll.offset().y)).max(0.0);

    // Estimate poster card row height from item aspect (e.g. 2:3 + label) so row virtualization matches layout.
    let probe_metrics = iris_api::GridMetrics::compute(
        ctx.allocated_w,
        spec.min_column_width,
        safe_gap,
        1,
        spec.prefetch_rows,
    );
    let col_w = probe_metrics.column_width.max(48.0);
    let aspect_ratio = extract_item_image_aspect(spec.item_tpl).unwrap_or(1.5);
    let card_h = (col_w * aspect_ratio + 34.0).clamp(96.0, 460.0);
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
            let Some(visit) = m.app.catalog_visits().active_visit() else {
                return div()
                    .id(SharedString::from(format!("wb-grid-empty-{}", spec.id)))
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
            "wb-grid-{}-{}",
            ctx.rctx.workbench_instance_id.0, spec.id
        )))
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .w_full()
        .max_h(px(ctx.allocated_h.max(120.0)))
        .overflow_y_scroll()
        .track_scroll(&grid_scroll)
        .flex()
        .flex_col()
        .gap(px(safe_gap))
        .role(Role::List)
        .aria_label(spec.id.to_owned())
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
    let show_load_more = visit.should_show_load_more_prompt()
        || (!visit.is_exhausted() && visit.next_cursor().is_some());
    if !show_load_more && visit.error().is_none() {
        return None;
    }
    Some(VisitFooterState {
        visit_id: visit.visit_id,
        plugin_id: visit.plugin_id.clone(),
        source_id: visit.source_id.clone(),
        folder_id: visit.folder_id.clone(),
        next_cursor: visit.next_cursor().map(str::to_owned),
        show_load_more,
        error: visit.error().cloned(),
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
