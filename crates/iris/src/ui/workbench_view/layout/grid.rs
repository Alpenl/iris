//! Virtualized `List` and `Grid` catalog renderers for custom declarative workbenches.

use std::ops::Range;

use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, Role, ScrollHandle,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_api::{SourceEntryKind, ViewBinding, ViewNode};
use iris_app::{CatalogVisit, CatalogVisitEntry, VisitPaginationState, WorkbenchNavigation as Nav};
use iris_core::locale::UiLocale;

use super::super::super::kit::{hstack, stable_element_id, text_label, vstack};
use super::super::super::{IrisWindow, WindowShell};
use super::super::ItemBindContext;
use super::{LayoutNodeCtx, host_button, render_view_node};
use crate::theme::ThemeTokens;

// Resolve source installation IDs and copy strings only for mounted items.
fn media_source_items(
    shell: &WindowShell,
    sources: &[iris_app::PluginMediaSource<'_>],
) -> Vec<ItemBindContext> {
    sources
        .iter()
        .map(|src| ItemBindContext {
            item_name: src.name.into(),
            source_plugin_id: src.plugin_id.into(),
            source_id: src.id.into(),
            source_installation_id: shell
                .plugins()
                .plugin_identity(src.plugin_id)
                .map(|(id, _)| id.into()),
            visit_id: None,
            entry_key: None,
            is_folder: true,
        })
        .collect()
}

pub(super) fn catalog_item(visit: &CatalogVisit, row: &CatalogVisitEntry) -> ItemBindContext {
    ItemBindContext {
        item_name: SharedString::from(&row.entry.name),
        source_plugin_id: SharedString::from(&visit.plugin_id),
        source_id: SharedString::from(&visit.source_id),
        source_installation_id: Some(SharedString::from(&visit.provider_installation_id)),
        visit_id: Some(visit.visit_id),
        entry_key: Some(row.key.clone()),
        is_folder: row.entry.kind == SourceEntryKind::Folder,
    }
}

enum Collection<'a> {
    Sources(&'a WindowShell, Vec<iris_app::PluginMediaSource<'a>>),
    Entries(&'a WindowShell, &'a CatalogVisit),
}

impl Collection<'_> {
    fn shell(&self) -> &WindowShell {
        match self {
            Self::Sources(shell, _) | Self::Entries(shell, _) => shell,
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Sources(_, sources) => sources.len(),
            Self::Entries(_, visit) => visit.entries.len(),
        }
    }

    fn visit(&self) -> Option<&CatalogVisit> {
        match self {
            Self::Entries(_, visit) => Some(visit),
            Self::Sources(..) => None,
        }
    }

    fn selected_index(&self) -> Option<usize> {
        let visit = self.visit()?;
        visit.entry_index(visit.selected_entry_id.as_ref()?)
    }

    fn items(self, range: Range<usize>) -> Vec<ItemBindContext> {
        match self {
            Self::Sources(shell, sources) => media_source_items(shell, &sources[range]),
            Self::Entries(_, visit) => visit.entries[range]
                .iter()
                .map(|row| catalog_item(visit, row))
                .collect(),
        }
    }
}

fn resolve_collection<'a>(
    ctx: &LayoutNodeCtx<'_>,
    kind: &'static str,
    id: &str,
    bind: ViewBinding,
    source: Option<&iris_api::CatalogSource>,
    columns: Option<usize>,
    cx: &'a mut Context<IrisWindow>,
) -> Option<(Collection<'a>, ScrollHandle, bool)> {
    let fixed = source.and_then(|src| super::catalog::ensure_fixed(ctx, src, cx));
    let shell = ctx.model.read(cx);
    let rows = match bind {
        ViewBinding::MediaSources => {
            Collection::Sources(shell, shell.plugins().browsable_media_sources())
        }
        ViewBinding::SourceEntries => Collection::Entries(
            shell,
            if source.is_some() {
                shell.plugins().live_catalog_visit(fixed?)?
            } else {
                ctx.rctx.pages.visit(shell)?
            },
        ),
        _ => return None,
    };
    let (scroll, reflow) = shell.workbench_ui.collection_scroll(
        ctx.rctx.element_id(kind, id),
        rows.visit().map(|v| v.visit_id),
        columns,
        shell.plugins().catalog_visits(),
    );
    Some((rows, scroll, reflow))
}

const LIST_GAP: f32 = 6.0;
const LIST_VIRTUALIZE_THRESHOLD: usize = 64;

// GPUI clamps stale and rubber-band offsets during layout, after we select
// the rows to mount. Count both partially visible rows even with zero prefetch.
fn viewport_rows(total: usize, stride: f32, gap: f32, height: f32, scroll_y: f32) -> Range<usize> {
    let max_y = (spacer_height(total, stride, gap) - height).max(0.0);
    let top = scroll_y.max(0.0).min(max_y);
    let first = (top / stride).floor() as usize;
    let end = ((top + height) / stride).ceil() as usize;
    first.min(total)..end.min(total)
}

fn aligned_row_count(height: f32, stride: f32, gap: f32) -> u32 {
    ((height + gap) / stride).floor().max(1.) as u32
}

fn list_window(total: usize, stride: f32, height: f32, scroll_y: f32) -> Range<usize> {
    const PREFETCH: usize = 8;
    let rows = viewport_rows(total, stride, LIST_GAP, height, scroll_y);
    rows.start.saturating_sub(PREFETCH)..rows.end.saturating_add(PREFETCH).min(total)
}

fn collection_row(it: &ItemBindContext, index: usize, total: usize) -> gpui::Stateful<gpui::Div> {
    div()
        .id(SharedString::from(it.stable_key()))
        .flex_none()
        .role(Role::ListItem)
        .aria_position_in_set(index + 1)
        .aria_size_of_set(total)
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
    let loc = model.read(cx).ui_locale();
    let Some((collection, list_scroll, _)) =
        resolve_collection(ctx, "list", id, bind, source.as_ref(), None, cx)
    else {
        return div()
            .id(ctx.rctx.element_id("list-empty", id))
            .flex_1()
            .p(px(16.))
            .text_size(t.text_sm)
            .text_color(t.text_muted)
            .child(loc.pick("正在加载…", "Loading…"))
            .into_any_element();
    };
    let total = collection.len();
    if total == 0 && matches!(&collection, Collection::Sources(..)) {
        return empty_sources(ctx, collection.shell());
    }
    let footer_el = collection
        .visit()
        .and_then(|v| render_visit_footer(ctx, v, collection.shell(), false));
    let pinned_row_h = fixed_item_height(item_tpl, ctx.allocated_w, t)
        .filter(|_| total > LIST_VIRTUALIZE_THRESHOLD);
    let (range, top_spacer_h, bottom_spacer_h) = if let Some(row_h) = pinned_row_h {
        let stride = (row_h + LIST_GAP).max(1.0);
        let range = list_window(total, stride, height, -f32::from(list_scroll.offset().y));
        let top = spacer_height(range.start, stride, LIST_GAP);
        let bottom = spacer_height(total - range.end, stride, LIST_GAP);
        (range, top, bottom)
    } else {
        (0..total, 0.0, 0.0)
    };
    let start_idx = range.start;
    let selected = collection.selected_index();
    let items = collection.items(range);
    let item_alloc_h = pinned_row_h.unwrap_or(height);
    let mut rows: Vec<AnyElement> = Vec::with_capacity(items.len());
    for (offset, it) in items.iter().enumerate() {
        let idx = start_idx + offset;
        let rendered_item = render_view_node(
            &ctx.with_item(Some(it), ctx.allocated_w, item_alloc_h),
            item_tpl,
            window,
            cx,
        );
        rows.push(
            collection_row(it, idx, total)
                .w_full()
                .when_some(pinned_row_h, |d, h| d.h(px(h)).overflow_hidden())
                .when(it.entry_key.is_some(), |d| {
                    d.aria_selected(selected == Some(idx))
                })
                .child(rendered_item)
                .into_any_element(),
        );
    }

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
/// [`iris_api::GridMetrics::compute`] (6 cols @ 1140px -> 3 cols @ 564px), stable visit and
/// playback identities, bounded stale-cursor recovery and AccessKit list semantics.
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
    let column_width = probe_metrics.column_width;
    let columns = probe_metrics.columns.max(1) as usize;
    let loc = model.read(cx).ui_locale();
    let Some((collection, grid_scroll, reflow_keep_focus)) =
        resolve_collection(ctx, "grid", id, bind, source.as_ref(), Some(columns), cx)
    else {
        return div()
            .id(ctx.rctx.element_id("grid-empty", id))
            .flex_1()
            .p(px(16.))
            .text_size(t.text_sm)
            .text_color(t.text_muted)
            .child(loc.pick("正在加载…", "Loading…"))
            .into_any_element();
    };
    let visit = collection.visit();
    let total_items = max_rows.map_or(collection.len(), |n| {
        collection.len().min(n as usize * columns)
    });
    if total_items == 0 && visit.is_none() {
        return empty_sources(ctx, collection.shell());
    }
    if total_items == 0 && max_rows.is_some() && visit.is_some_and(CatalogVisit::is_exhausted) {
        return div().into_any_element();
    }
    let total_rows = total_items.div_ceil(columns);
    let mut scroll_y = -f32::from(grid_scroll.offset().y);
    let card_h = grid_item_height(item_tpl, column_width.max(48.), t);
    let row_stride = (card_h + safe_gap).max(1.0);
    if reflow_keep_focus
        && max_rows.is_none()
        && let Some(visit) = visit
    {
        // Align the new position using complete rows only. The old offset can
        // intersect two partial rows, neither of which fits after realigning.
        let requested = (scroll_y / row_stride).floor() as u32;
        let full_rows = aligned_row_count(ctx.allocated_h, row_stride, safe_gap);
        let anchor = visit.compute_grid_window(
            ctx.allocated_w,
            min_column_width,
            safe_gap,
            full_rows,
            prefetch_rows,
            requested,
            true,
        );
        if anchor.first_visible_row != requested
            || anchor.focused_index.is_some()
            || visit.scroll_anchor_entry_id.is_some()
        {
            scroll_y = anchor.first_visible_row as f32 * row_stride;
            grid_scroll.set_offset(gpui::point(px(0.), px(-scroll_y)));
        }
    }
    let (start_idx, end_idx) = if max_rows.is_some() {
        (0, total_items)
    } else {
        let visible = viewport_rows(
            total_rows,
            row_stride,
            safe_gap,
            ctx.allocated_h.max(120.),
            scroll_y,
        );
        iris_api::GridMetrics::compute(
            ctx.allocated_w,
            min_column_width,
            safe_gap,
            visible.len() as u32,
            prefetch_rows,
        )
        .visible_item_range(visible.start as u32, total_items)
    };
    let selected = collection.selected_index();
    let footer_el = visit
        .filter(|v| {
            max_rows.is_none()
                || v.error().is_some()
                || v.loading()
                || v.should_show_load_more_prompt()
        })
        .and_then(|v| render_visit_footer(ctx, v, collection.shell(), false));
    let visible_items = collection.items(start_idx..end_idx);
    let top_spacer_h = spacer_height(start_idx / columns, row_stride, safe_gap);
    let bottom_spacer_h = spacer_height(
        total_rows.saturating_sub(end_idx.div_ceil(columns)),
        row_stride,
        safe_gap,
    );

    // Group materialized slice into rows of `columns` width.
    let mut row_elements: Vec<AnyElement> = Vec::new();
    for (chunk_idx, chunk) in visible_items.chunks(columns).enumerate() {
        let mut cells: Vec<AnyElement> = Vec::with_capacity(chunk.len());
        for (col_idx, it) in chunk.iter().enumerate() {
            let abs_idx = start_idx + chunk_idx * columns + col_idx;
            let card = render_view_node(
                &ctx.with_item(Some(it), column_width, card_h),
                item_tpl,
                window,
                cx,
            );
            cells.push(
                collection_row(it, abs_idx, total_items)
                    .w(px(column_width))
                    .aria_selected(selected == Some(abs_idx))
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

fn empty_sources(ctx: &LayoutNodeCtx<'_>, shell: &WindowShell) -> AnyElement {
    let model = ctx.model;
    let loc = shell.ui_locale();
    let t = ctx.rctx.tokens;
    let pages = ctx.rctx.pages.clone();
    let mut actions = hstack(8.).flex_wrap().justify_center();
    let providers = shell.plugins().window().source_providers();
    if providers.is_empty() {
        actions = actions.child(host_button(
            model,
            t,
            ctx.rctx.element_id("source-settings", ctx.path),
            loc.pick("管理插件", "Manage plugins"),
            true,
            move |shell, window, cx| {
                if !shell.has_active_modal()
                    && shell
                        .app
                        .active_custom_workbench()
                        .and_then(|wb| pages.read(wb, |_| ()))
                        .is_some()
                {
                    shell.open_settings_tab(
                        Some(crate::ui::state::SettingsTab::Plugins),
                        Some(window),
                        cx,
                    );
                }
            },
        ));
    }
    for (pid, provider) in providers {
        let Some((owner, digest)) = shell.plugins().plugin_identity(&pid) else {
            continue;
        };
        let owner = owner.to_owned();
        let label = format!(
            "{} {}",
            loc.pick("连接", "Connect"),
            provider.display_short_name()
        );
        let cmd = provider.add_command_id;
        let pages = ctx.rctx.pages.clone();
        actions = actions.child(host_button(
            model,
            t,
            stable_element_id("wb-provider-add", (&pid, &cmd, &owner, digest)),
            label,
            true,
            move |shell, window, cx| {
                if !shell.has_active_modal()
                    && shell
                        .app
                        .active_custom_workbench()
                        .and_then(|wb| pages.read(wb, |_| ()))
                        .is_some()
                    && shell.plugins().plugin_identity(&pid) == Some((owner.as_str(), digest))
                    && shell
                        .plugins()
                        .window()
                        .source_providers()
                        .iter()
                        .any(|(p, spec)| p == &pid && spec.add_command_id == cmd)
                {
                    shell.invoke_plugin_command(&pid, &cmd, window, cx);
                }
            },
        ));
    }
    vstack(10.)
        .w_full()
        .flex_1()
        .min_h_0()
        .items_center()
        .justify_center()
        .text_size(t.text_sm)
        .text_color(t.text_muted)
        .child(loc.pick("还没有片库", "No library yet"))
        .child(actions)
        .into_any_element()
}

#[derive(Debug, PartialEq, Eq)]
enum Footer<'a> {
    Loading,
    Fetch(&'a str),
    Manual {
        cursor: Option<&'a str>,
        retry: bool,
    },
    Empty,
}

fn footer(
    state: &VisitPaginationState,
    loading: bool,
    empty: bool,
    stalled: bool,
) -> Option<Footer<'_>> {
    if loading {
        return Some(Footer::Loading);
    }
    match state {
        VisitPaginationState::Paging { next_cursor } if !stalled => {
            Some(Footer::Fetch(next_cursor))
        }
        // The host exhausted its bounded stale-cursor recovery. A deliberate retry
        // continues at that cursor, never automatically starts another recovery.
        VisitPaginationState::Paging { next_cursor }
        | VisitPaginationState::PromptLoadMore { next_cursor, .. } => Some(Footer::Manual {
            cursor: Some(next_cursor),
            retry: true,
        }),
        VisitPaginationState::Failed(_) => Some(Footer::Manual {
            cursor: None,
            retry: true,
        }),
        VisitPaginationState::Exhausted => empty.then_some(Footer::Empty),
        VisitPaginationState::Idle | VisitPaginationState::StaleRequery { .. } => {
            Some(Footer::Loading)
        }
    }
}

pub(super) fn render_visit_footer(
    ctx: &LayoutNodeCtx<'_>,
    visit: &CatalogVisit,
    shell: &WindowShell,
    episodes: bool,
) -> Option<AnyElement> {
    let loc = shell.ui_locale();
    let progress = (visit.page_generation(), visit.entries.len());
    let state = footer(
        visit.pagination(),
        visit.loading(),
        visit.entries.is_empty(),
        shell.workbench_ui.last_fetch.get(&visit.visit_id) == Some(&progress),
    )?;
    let model = ctx.model;
    let t = ctx.rctx.tokens;
    let pages = ctx.rctx.pages.clone();
    let vid = visit.visit_id;
    // The visit limits automatic indexing of episode directories by both
    // cursor count and entry count. Further pages require an explicit click.
    let state = match state {
        Footer::Fetch(cursor) if episodes && visit.episode_page_cursor().is_none() => {
            Footer::Manual {
                cursor: Some(cursor),
                retry: false,
            }
        }
        other => other,
    };
    let generation = visit.page_generation();
    let wrap = hstack(8.)
        .w_full()
        .flex_none()
        .py(px(10.))
        .justify_center()
        .text_size(t.text_sm)
        .text_color(t.text_dim);
    let loading = loc.pick("正在加载…", "Loading…");
    let wrap = match state {
        Footer::Empty => wrap.child(match visit.query.as_deref() {
            Some(query) => match loc {
                UiLocale::ZhHans => format!("没找到「{query}」"),
                UiLocale::En => format!("No results for “{query}”"),
            },
            None => loc.pick("这一页没有内容", "This page is empty").to_owned(),
        }),
        Footer::Loading => wrap.child(loading),
        Footer::Manual { cursor, retry } => {
            let cursor = cursor.map(str::to_owned);
            wrap.when(retry, |wrap| {
                wrap.child(text_label(
                    loc.pick("没加载出来", "Couldn’t load"),
                    t.text_sm,
                    t.danger,
                ))
            })
            .child(host_button(
                model,
                t,
                stable_element_id("wb-visit-retry", (vid, generation, &cursor)),
                if retry {
                    loc.pick("重试", "Retry")
                } else {
                    loc.pick("加载更多", "Load more")
                },
                true,
                move |shell, window, cx| {
                    if shell.has_blocking_overlay() {
                        return;
                    }
                    let request = match &cursor {
                        Some(cursor) => Nav::More {
                            visit: vid,
                            generation,
                            cursor,
                        },
                        None => Nav::Retry {
                            visit: vid,
                            generation,
                        },
                    };
                    pages.request(shell, request, Some(window), cx);
                },
            ))
        }
        Footer::Fetch(cursor) => {
            let weak = model.downgrade();
            let cursor = cursor.to_owned();
            // A virtualized row can be mounted far outside the scroll mask.
            // Only a visible footer may request the next page. The model fences
            // concurrent mounts, superseded visits, generations and cursors.
            wrap.relative().child(loading).child(
                gpui::canvas(
                    move |bounds, window, _| {
                        window.is_visible()
                            && !bounds.intersect(&window.content_mask().bounds).is_empty()
                    },
                    move |_, visible, _, cx| {
                        if !visible {
                            return;
                        }
                        cx.defer(move |cx| {
                            let _ = weak.update(cx, |shell, cx| {
                                if !shell.has_blocking_overlay()
                                    && shell.plugins().live_catalog_visit(vid).is_some_and(|v| {
                                        matches!(
                                            v.pagination(),
                                            VisitPaginationState::Paging { .. }
                                        )
                                    })
                                    && pages.request(
                                        shell,
                                        Nav::More {
                                            visit: vid,
                                            generation,
                                            cursor: &cursor,
                                        },
                                        None,
                                        cx,
                                    )
                                {
                                    let visits = shell.app.plugins().catalog_visits();
                                    let fetched = &mut shell.workbench_ui.last_fetch;
                                    fetched.retain(|id, _| visits.visit(*id).is_some());
                                    fetched.insert(vid, progress);
                                }
                            });
                        });
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
        }
    };
    Some(wrap.into_any_element())
}

fn grid_item_height(node: &ViewNode, width: f32, t: ThemeTokens) -> f32 {
    fixed_item_height(node, width, t)
        .filter(|h| *h > 0.)
        .or_else(|| poster_card_height(node, width, t.text_sm))
        .unwrap_or_else(|| (width * 1.5 + 34.0).clamp(96.0, 460.0))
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

fn fixed_item_height(node: &ViewNode, width: f32, t: ThemeTokens) -> Option<f32> {
    use iris_api::{ButtonShape, FlowDirection};
    match node {
        ViewNode::Button {
            shape: Some(ButtonShape::Rect { height, .. }),
            ..
        } => Some(*height),
        ViewNode::Button {
            shape: Some(ButtonShape::Circle { radius, .. }),
            ..
        } => Some(*radius * 2.0),
        ViewNode::Button { image: Some(_), .. } => poster_card_height(node, width, t.text_sm),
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
                        max_h = max_h.max(fixed_item_height(child, child_w, t)?);
                    }
                    Some(pad * 2.0 + max_h)
                }
                FlowDirection::Column => {
                    let gaps = g * children.len().saturating_sub(1) as f32;
                    let mut sum_h = 0.0_f32;
                    for child in children {
                        sum_h += fixed_item_height(child, inner_w, t)?;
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
    fn continuation_is_automatic_only_for_idle_ordinary_pages() {
        use iris_app::CatalogPaginationError;
        let page = VisitPaginationState::Paging {
            next_cursor: " page ".into(),
        };
        assert_eq!(
            footer(&page, false, false, false),
            Some(Footer::Fetch(" page "))
        );
        assert_eq!(footer(&page, true, false, false), Some(Footer::Loading));
        assert_eq!(
            footer(&page, false, false, true),
            Some(Footer::Manual {
                cursor: Some(" page "),
                retry: true
            })
        );
        assert_eq!(footer(&page, true, true, true), Some(Footer::Loading));
        let paused = VisitPaginationState::PromptLoadMore {
            next_cursor: "resume".into(),
            pages_used: 2,
        };
        assert_eq!(
            footer(&paused, false, false, false),
            Some(Footer::Manual {
                cursor: Some("resume"),
                retry: true
            })
        );
        let failed =
            VisitPaginationState::Failed(CatalogPaginationError::SourceFailed("private".into()));
        assert_eq!(
            footer(&failed, false, true, false),
            Some(Footer::Manual {
                cursor: None,
                retry: true
            })
        );
        assert_eq!(
            footer(&VisitPaginationState::Exhausted, false, true, false),
            Some(Footer::Empty)
        );
        assert_eq!(
            footer(&VisitPaginationState::Exhausted, false, false, false),
            None
        );
    }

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
    fn grid_mounts_partial_rows_but_realigns_focus_using_whole_rows() {
        assert_eq!(viewport_rows(84, 317., 12., 628., 157.), 0..3);
        assert_eq!(viewport_rows(2, 44., 12., 430., 4650.), 0..2);
        assert_eq!(viewport_rows(500, 44., 12., 2160., -40.), 0..50);
        // At half a row, five rows intersect the view. Only three fit
        // when aligning to a row boundary to reveal the focused item.
        assert_eq!(viewport_rows(6, 32., 0., 120., 16.), 0..5);
        let rows = aligned_row_count(120., 32., 0.);
        assert_eq!(rows, 3);
        let target = (6 - rows) as f32 * 32.;
        assert!(viewport_rows(6, 32., 0., 120., target).contains(&5));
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
            fixed_item_height(&two_card_row, 440.0, t),
            Some(20.0 + expected_child)
        );

        // When 2 * 80 + 20 = 180 > inner_w (200 - 40 = 160), row wraps onto multiple lines -> None.
        assert_eq!(fixed_item_height(&two_card_row, 200.0, t), None);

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
            assert_eq!(fixed_item_height(&node, 160.0, t), None);
        }
        let mut button = poster_btn("label");
        if let ViewNode::Button { image, .. } = &mut button {
            *image = None;
        }
        assert_eq!(fixed_item_height(&button, 160.0, t), None);
        if let ViewNode::Button { shape, .. } = &mut button {
            *shape = Some(iris_api::ButtonShape::Rect {
                width: 160.,
                height: 32.,
                radius: None,
            });
        }
        assert_eq!(grid_item_height(&button, 160., t), 32.);
        assert_eq!(
            grid_item_height(&two_card_row, 440., t),
            20. + expected_child
        );
    }
}
