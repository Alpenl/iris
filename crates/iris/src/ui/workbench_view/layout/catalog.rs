//! Host controls for the catalog visit owned by the visible page.
use super::super::Nav;
use super::{
    IrisWindow, ItemBindContext, LayoutNodeCtx, WindowShell, grid::catalog_item, host_button,
};
use crate::ui::kit::text_field::{TextFieldSpec, render_text_field};
use crate::ui::kit::{stable_element_id, stable_ui_hash, vstack};
use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_api::v2::source::SourceEntry;
use iris_api::{CatalogSource, ViewAction, ViewNode};
use iris_app::sidebar_pages::EpisodeNumbers;
use std::rc::Rc;

pub(super) fn ensure_fixed(
    ctx: &LayoutNodeCtx<'_>,
    src: &CatalogSource,
    cx: &mut Context<IrisWindow>,
) -> Option<u64> {
    let plugin = &ctx.rctx.plugin_id;
    let shell = ctx.model.read(cx);
    let pages = &ctx.rctx.pages;
    if let Some(v) = shell.plugins().catalog_visits().fixed_visit(
        plugin,
        src,
        pages.mount.as_ref().map(|m| m.generation),
        pages.path.as_deref(),
        pages.page_id.as_deref(),
    ) {
        return shell
            .plugins()
            .live_catalog_visit(v.visit_id)
            .map(|v| v.visit_id);
    }
    let pages = pages.clone();
    let plugin = plugin.clone();
    let source = src.clone();
    let weak = ctx.model.downgrade();
    cx.defer(move |cx| {
        let _ = weak.update(cx, |shell, cx| {
            pages.request(
                shell,
                Nav::Fixed {
                    plugin: &plugin,
                    source: &source,
                },
                None,
                cx,
            );
        });
    });
    None
}

pub(super) fn source_item(
    ctx: &LayoutNodeCtx<'_>,
    src: &CatalogSource,
    cx: &mut Context<IrisWindow>,
) -> Option<ItemBindContext> {
    let id = ensure_fixed(ctx, src, cx)?;
    let v = ctx.model.read(cx).plugins().live_catalog_visit(id)?;
    Some(ItemBindContext {
        item_name: SharedString::from(&v.tab_label),
        source_plugin_id: SharedString::from(&v.plugin_id),
        source_id: SharedString::from(&v.source_id),
        source_installation_id: Some(SharedString::from(&v.provider_installation_id)),
        visit_id: Some(id),
        entry_key: None,
        is_folder: true,
    })
}

pub(super) fn render(
    ctx: &LayoutNodeCtx<'_>,
    node: &ViewNode,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let model = ctx.model;
    let pages = ctx.rctx.pages.clone();
    let t = ctx.rctx.tokens;
    let fixed = match node {
        ViewNode::SearchField {
            source: Some(src), ..
        } => Some(ensure_fixed(ctx, src, cx)),
        _ => None,
    };
    let shell = model.read(cx);
    let visit = match fixed {
        Some(id) => id.and_then(|id| shell.plugins().live_catalog_visit(id)),
        None => pages.visit(shell),
    };
    let Some(v) = visit else {
        return div().into_any_element();
    };
    let id = v.visit_id;
    let key = ctx
        .rctx
        .element_id("catalog", node.id().unwrap_or_default());
    let loc = shell.ui_locale();
    match node {
        ViewNode::SearchField {
            placeholder,
            target,
            ..
        } => {
            if !shell
                .plugins()
                .window()
                .media_sources()
                .iter()
                .any(|(p, _, s)| *p == v.plugin_id && s.id == v.source_id && s.supports_search)
            {
                return div()
                    .text_color(t.text_dim)
                    .child(loc.pick("此来源不支持搜索", "Search unavailable"))
                    .into_any_element();
            }
            let target = target.clone();
            let field = crate::ui::state::catalog_field(pages.instance.0, id, &key);
            let submit = field.clone();
            let enter = Rc::new(
                move |shell: &mut WindowShell,
                      window: &mut Window,
                      cx: &mut Context<WindowShell>| {
                    let query = shell.form_value(&submit).to_owned();
                    pages.request(
                        shell,
                        Nav::Search {
                            visit: id,
                            query: &query,
                            destination: &target,
                        },
                        Some(window),
                        cx,
                    );
                },
            );
            render_text_field(
                model,
                TextFieldSpec::form(
                    field,
                    v.query.clone(),
                    placeholder.clone(),
                    false,
                    Some(enter),
                ),
                Some(window),
                cx,
            )
        }
        ViewNode::SourceFilters { .. } => {
            let mut list = vstack(4.).w_full();
            let origin = Rc::new(v.request());
            // Match filter_request: rapid edits of another filter keep this
            // option live, but a different query or source cannot inherit it.
            let scope = stable_ui_hash((
                &key,
                &origin.provider_installation_id,
                &origin.plugin_id,
                &origin.source_id,
                &origin.folder_id,
                &origin.query,
                &origin.sort,
            ));
            for f in &v.filters {
                let mut strip = div()
                    .id(stable_element_id("wb-filter", (scope, &f.id)))
                    .flex()
                    .gap(px(4.))
                    .items_center()
                    .overflow_x_scroll()
                    .child(f.label.clone());
                let selected = v.filter.get(&f.id).or(f.selected.as_ref());
                for option in &f.options {
                    let field = f.id.clone();
                    let value = option.value.clone();
                    let pages = pages.clone();
                    let active = selected == Some(&value);
                    let origin = origin.clone();
                    strip = strip.child(
                        host_button(
                            model,
                            t,
                            stable_element_id("wb-option", &value),
                            option.label.clone(),
                            !active || !f.required,
                            move |shell, w, cx| {
                                pages.request(
                                    shell,
                                    Nav::Filter {
                                        origin: &origin,
                                        field: &field,
                                        value: &value,
                                    },
                                    Some(w),
                                    cx,
                                );
                            },
                        )
                        .flex_none()
                        // AccessKit maps button state to Toggle, not SelectionItem.
                        .aria_toggled(active.into())
                        .when(active, |b| b.border_color(t.accent)),
                    );
                }
                list = list.child(strip);
            }
            list.into_any_element()
        }
        ViewNode::SiblingPicker { .. } if v.siblings.len() > 1 => {
            let active = v
                .siblings
                .iter()
                .position(|season| Some(&season.id) == v.folder_id.as_ref())
                .unwrap_or(0);
            let generation = v.page_generation();
            picker(
                ctx,
                format!("{key}:{id}:{generation}").into(),
                Picker::Siblings(&v.siblings),
                active,
                cx,
                move |index, shell, w, cx| {
                    pages.request(
                        shell,
                        Nav::Sibling {
                            visit: id,
                            generation,
                            index,
                        },
                        Some(w),
                        cx,
                    );
                },
            )
        }
        ViewNode::NumberGrid { target, .. } => episodes(ctx, key, id, target.clone(), window, cx),
        _ => div().into_any_element(),
    }
}

enum Picker<'a> {
    Siblings(&'a [SourceEntry]),
    Segments(&'a EpisodeIndex),
}

/// Short lists fit inline. A constrained viewport keeps one selected label
/// visible and expands a bounded, scrollable set of choices on demand.
fn picker(
    ctx: &LayoutNodeCtx<'_>,
    key: SharedString,
    items: Picker<'_>,
    active: usize,
    cx: &gpui::App,
    choose: impl Fn(usize, &mut WindowShell, &mut Window, &mut Context<WindowShell>) + 'static,
) -> AnyElement {
    let t = ctx.rctx.tokens;
    let model = ctx.model;
    let shell = model.read(cx);
    let loc = shell.ui_locale();
    let (count, compact) = match items {
        Picker::Siblings(rows) => (rows.len(), rows.len() > 3),
        Picker::Segments(index) => (
            index.groups.len(),
            index.groups.len() as f32 * 94. > ctx.allocated_w,
        ),
    };
    let label = |i: usize| match items {
        Picker::Segments(index) => index.label(i),
        Picker::Siblings(rows) => {
            let season = &rows[i];
            season.badge.as_ref().map_or_else(
                || season.name.clone(),
                |badge| format!("{} · {badge}", season.name),
            )
        }
    };
    let choose = Rc::new(choose);
    let choice = |i: usize, step: Option<&'static str>| {
        let target = match items {
            Picker::Siblings(rows) => stable_ui_hash(&rows[i].id),
            Picker::Segments(index) => u64::from(index.groups[i]),
        };
        let choose = choose.clone();
        host_button(
            model,
            t,
            stable_element_id("wb-choice", (&key, step.is_some(), target)),
            step.map_or_else(|| label(i), str::to_owned),
            i != active,
            move |shell, w, cx| {
                shell.workbench_ui.catalog_picker = None;
                choose(i, shell, w, cx)
            },
        )
        .flex_none()
    };
    let open = shell.workbench_ui.catalog_picker.as_ref() == Some(&key);
    let mut root = vstack(4.).flex_none().w_full().min_w_0();
    let mut row = div().id(key.clone()).w_full().min_w_0().flex().gap(px(5.));
    if compact {
        let toggle = key.clone();
        let header = host_button(
            model,
            t,
            stable_element_id("wb-picker-toggle", &key),
            format!("{} {}", label(active), if open { "▴" } else { "▾" }),
            true,
            move |shell, _, cx| {
                shell.workbench_ui.catalog_picker = (!open).then(|| toggle.clone());
                shell.notify_ui(cx);
            },
        )
        .aria_expanded(open)
        .flex_1();
        let mut head = div().flex().w_full().min_w_0().gap(px(4.));
        if matches!(items, Picker::Segments(_)) {
            head = head
                .child(choice(
                    active.saturating_sub(1),
                    Some(loc.pick("上一段", "Previous")),
                ))
                .child(header)
                .child(choice(
                    (active + 1).min(count - 1),
                    Some(loc.pick("下一段", "Next")),
                ));
        } else {
            head = head.child(header);
        }
        root = root.child(head);
        if !open {
            return root.into_any_element();
        }
        row = row.flex_col().max_h(px(156.)).overflow_y_scroll();
    } else {
        row = row.overflow_x_scroll();
    }
    for i in 0..count {
        row = row.child(
            choice(i, None)
                .aria_toggled((i == active).into())
                .when(i == active, |b| b.border_color(t.accent)),
        );
    }
    root.child(row).into_any_element()
}

const EPISODE_SEGMENT: u32 = 100;

/// One snapshot per window. Only fully numbered visits group by episode
/// number; mixed titles keep the provider's order and page by position.
pub(in crate::ui::workbench_view) struct EpisodeIndex {
    numbers: Option<EpisodeNumbers>,
    groups: Vec<u32>,
    last: u32,
    watched: Option<u32>,
}

impl EpisodeIndex {
    fn new<'a>(
        mut rows: impl ExactSizeIterator<Item = (&'a str, Option<f32>)> + Clone + DoubleEndedIterator,
    ) -> Self {
        let Some(numbers) = EpisodeNumbers::new(rows.clone().map(|(title, _)| title)) else {
            let last = rows.len() as u32;
            let watched = rows
                .rposition(|(_, ratio)| ratio.is_some_and(|r| r > 0.))
                .map(|i| i as u32 / EPISODE_SEGMENT);
            return Self {
                numbers: None,
                groups: (0..last.div_ceil(EPISODE_SEGMENT)).collect(),
                last,
                watched,
            };
        };
        let mut groups = Vec::new();
        let mut last = 0;
        let mut watched = None;
        for (i, (_, ratio)) in rows.enumerate() {
            let n = numbers.at(i);
            last = last.max(n);
            let group = (n - 1) / EPISODE_SEGMENT;
            if groups.last() != Some(&group) {
                groups.push(group);
            }
            if ratio.is_some_and(|r| r > 0.) {
                watched = watched.max(Some(group));
            }
        }
        groups.sort_unstable();
        groups.dedup();
        groups.shrink_to_fit();
        Self {
            numbers: Some(numbers),
            groups,
            last,
            watched,
        }
    }

    fn label(&self, i: usize) -> String {
        let base = self.groups[i] * EPISODE_SEGMENT;
        let end = base.saturating_add(EPISODE_SEGMENT).min(self.last);
        format!("{}–{end}", base + 1)
    }

    fn segment(&self, i: usize) -> u32 {
        self.numbers.as_ref().map_or(i as u32, |n| n.at(i) - 1) / EPISODE_SEGMENT
    }

    fn active(&self, requested: Option<u32>, playing: Option<usize>) -> usize {
        let find = |id| self.groups.binary_search(&id).ok();
        requested
            .and_then(find)
            .or_else(|| {
                playing
                    .map(|i| self.segment(i))
                    .or(self.watched)
                    .and_then(find)
            })
            .unwrap_or_default()
    }

    fn visible(&self, active: usize, total: usize) -> impl Iterator<Item = usize> + '_ {
        let group = self.groups.get(active).copied().unwrap_or_default();
        let base = group * EPISODE_SEGMENT;
        let end = base.saturating_add(EPISODE_SEGMENT);
        let ordinal = self
            .numbers
            .is_none()
            .then_some(base as usize..(end as usize).min(total));
        self.numbers
            .iter()
            .flat_map(move |numbers| numbers.slots(base + 1, end))
            .chain(ordinal.into_iter().flatten())
    }
}

// Appending a page keeps the generation, but changes the available jump
// targets. Render and Enter must use the same live snapshot.
fn episode_index(shell: &WindowShell, visit: &iris_app::CatalogVisit) -> Rc<EpisodeIndex> {
    let stamp = (visit.visit_id, visit.page_generation(), visit.entries.len());
    let mut cache = shell.workbench_ui.episode_index.borrow_mut();
    if let Some((cached, index)) = cache.as_ref()
        && *cached == stamp
    {
        return index.clone();
    }
    let index = Rc::new(EpisodeIndex::new(
        visit
            .entries
            .iter()
            .map(|e| (e.entry.name.as_str(), e.entry.watched_ratio)),
    ));
    *cache = Some((stamp, index.clone()));
    index
}

fn episodes(
    ctx: &LayoutNodeCtx<'_>,
    key: SharedString,
    id: u64,
    target: Option<String>,
    window: &Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let model = ctx.model;
    let pages = &ctx.rctx.pages;
    let shell = model.read(cx);
    let t = ctx.rctx.tokens;
    let loc = shell.ui_locale();
    let v = shell.plugins().live_catalog_visit(id).unwrap();
    let generation = v.page_generation();
    if let Some(cursor) = v.episode_page_cursor().map(String::from) {
        let weak = model.downgrade();
        let pending = pages.clone();
        cx.defer(move |cx| {
            let _ = weak.update(cx, |s, cx| {
                pending.request(
                    s,
                    Nav::More {
                        visit: id,
                        generation,
                        cursor: &cursor,
                    },
                    None,
                    cx,
                );
            });
        });
    }
    let shell = model.read(cx);
    let v = shell.plugins().live_catalog_visit(id).unwrap();
    let current = shell.app.playing_visit_entry_index(v);
    // Only a pinned catalog can be collected again without mixing episodes from
    // different snapshots. Other sources supply their playlist when resolving.
    let play_action = if v.has_stable_revision() {
        ViewAction::PlayGroup
    } else {
        ViewAction::PlayEntry
    };
    let total_entries = v.entries.len();
    let index = episode_index(shell, v);
    let mut result = vstack(6.).w_full().min_h_0().flex_1();
    let active = index.active(v.episode_segment, current);
    if index.groups.len() > 1 {
        let target_page = pages.clone();
        let selected = index.clone();
        result = result.child(picker(
            ctx,
            format!("{key}:{id}:{generation}").into(),
            Picker::Segments(&index),
            active,
            cx,
            move |i, shell, _, cx| {
                target_page.request(
                    shell,
                    Nav::Episode {
                        visit: id,
                        generation,
                        segment: Some(selected.groups[i]),
                        jump_slot: None,
                    },
                    None,
                    cx,
                );
            },
        ));
        if index.numbers.is_some() {
            let field = crate::ui::state::catalog_field(pages.instance.0, id, &key);
            let submit = field.clone();
            let pages = pages.clone();
            let target = target.clone();
            let enter = Rc::new(
                move |shell: &mut WindowShell, w: &mut Window, cx: &mut Context<WindowShell>| {
                    let Ok(n) = shell.form_value(&submit).trim().parse::<u32>() else {
                        return;
                    };
                    let Some(v) = pages
                        .visit(shell)
                        .filter(|v| v.visit_id == id && v.page_generation() == generation)
                    else {
                        return;
                    };
                    let index = episode_index(shell, v);
                    let Some(numbers) = &index.numbers else {
                        return;
                    };
                    let Some(slot) = numbers.first_slot(n) else {
                        shell.show_toast(
                            match loc {
                                iris_core::locale::UiLocale::En => format!("No episode {n}"),
                                _ => format!("没有第 {n} 集"),
                            },
                            cx,
                        );
                        return;
                    };
                    let item = catalog_item(v, &v.entries[slot]);
                    let play = v.episode_jump() == Some((n, slot));
                    if !pages.request(
                        shell,
                        Nav::Episode {
                            visit: id,
                            generation,
                            segment: (!play).then_some((n - 1) / EPISODE_SEGMENT),
                            jump_slot: (!play).then_some(slot),
                        },
                        None,
                        cx,
                    ) {
                        return;
                    }
                    if play {
                        shell.execute_workbench_action(
                            &pages,
                            play_action,
                            target.as_deref(),
                            Some(&item),
                            w,
                            cx,
                        );
                    }
                    shell.notify_ui(cx);
                },
            );
            result = result.child(render_text_field(
                model,
                TextFieldSpec::form(
                    field,
                    None,
                    loc.pick("跳到第 N 集", "Go to episode"),
                    false,
                    Some(enter),
                ),
                Some(window),
                cx,
            ));
        }
    }
    let (scroll, _) = shell.workbench_ui.collection_scroll(
        ctx.rctx.element_id("episodes", ctx.path),
        Some(id),
        None,
        shell.plugins().catalog_visits(),
    );
    #[cfg(any(debug_assertions, feature = "devtools"))]
    if !ctx.rctx.in_slot() {
        *shell.workbench_ui.page_scroll.borrow_mut() = Some(scroll.clone());
    }
    let mut cells = div()
        .id(stable_element_id("episodes", (&key, id)))
        .track_scroll(&scroll)
        .w_full()
        .min_h_0()
        .flex_1()
        .overflow_y_scroll()
        .flex()
        .flex_wrap()
        .content_start()
        .gap(px(5.));
    let jump = v.episode_jump().map(|(_, slot)| slot);
    for i in index.visible(active, total_entries) {
        let entry = &v.entries[i];
        let n = index.numbers.as_ref().map(|nums| nums.at(i));
        let selected = current == Some(i) || (n.is_some() && jump == Some(i));
        let label = n.map_or_else(|| entry.entry.name.clone(), |n| n.to_string());
        let pages = pages.clone();
        let target = target.clone();
        let item = catalog_item(v, entry);
        cells = cells.child(
            host_button(
                model,
                t,
                stable_element_id("episode", (generation, &entry.key)),
                label,
                entry.entry.is_playable(),
                move |shell, w, cx| {
                    if !pages.request(
                        shell,
                        Nav::Episode {
                            visit: id,
                            generation,
                            segment: None,
                            jump_slot: None,
                        },
                        None,
                        cx,
                    ) {
                        return;
                    }
                    shell.execute_workbench_action(
                        &pages,
                        play_action,
                        target.as_deref(),
                        Some(&item),
                        w,
                        cx,
                    );
                },
            )
            .when_some(
                shell.workbench_ui.catalog_focus.as_ref().filter(|row| {
                    row.visit == id && row.key == entry.key && entry.entry.is_playable()
                }),
                |button, row| {
                    #[cfg(any(debug_assertions, feature = "devtools"))]
                    row.position.set(Some(i));
                    button.track_focus(&row.handle)
                },
            )
            .min_w(px(44.))
            .flex_none()
            .aria_label(n.map_or_else(
                || entry.entry.name.clone(),
                |n| match loc {
                    iris_core::locale::UiLocale::En => format!("Episode {n}"),
                    _ => format!("第 {n} 集"),
                },
            ))
            .aria_toggled(selected.into())
            .when(selected, |b| b.border_color(t.accent))
            .when_some(entry.entry.watched_ratio.filter(|r| *r > 0.), |b, r| {
                b.relative().text_color(t.text_dim).when(r < 1., |b| {
                    b.child(
                        div()
                            .absolute()
                            .left_0()
                            .bottom_0()
                            .h(px(2.))
                            .w(gpui::relative(r))
                            .bg(t.accent),
                    )
                })
            }),
        );
    }
    result.child(cells).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn episode_groups_preserve_sparse_order_and_use_ordinal_pages_for_mixed_titles() {
        let numbered = EpisodeIndex::new(
            [
                ("第 208 集", Some(0.5)),
                ("P2", Some(1.0)),
                ("208", None),
                ("4294967295", None),
            ]
            .into_iter(),
        );
        assert_eq!(numbered.groups, [0, 2, 42_949_672]);
        assert_eq!(numbered.label(2), "4294967201–4294967295");
        assert_eq!(numbered.active(None, None), 1);
        assert_eq!(numbered.active(Some(1), Some(1)), 0);
        assert_eq!(numbered.active(Some(2), Some(1)), 1);
        assert_eq!(numbered.visible(1, 4).collect::<Vec<_>>(), [0, 2]);
        assert_eq!(numbered.numbers.unwrap().first_slot(208), Some(0));

        let sorted = EpisodeIndex::new(
            ["1", "100", "P101", "第 101 集", "201", "4294967295"]
                .into_iter()
                .map(|name| (name, None)),
        );
        assert_eq!(sorted.visible(1, 6).collect::<Vec<_>>(), [2, 3]);
        assert_eq!(sorted.visible(3, 6).collect::<Vec<_>>(), [5]);
        let numbers = sorted.numbers.unwrap();
        assert_eq!(numbers.first_slot(101), Some(2));
        assert_eq!(numbers.first_slot(102), None);
        assert_eq!(numbers.first_slot(u32::MAX), Some(5));

        let mixed = EpisodeIndex::new((0..203).map(|i| {
            (
                if i == 202 { "花絮" } else { "P2" },
                (i == 160).then_some(0.5),
            )
        }));
        assert!(mixed.numbers.is_none());
        assert_eq!(mixed.active(None, None), 1);
        assert_eq!(mixed.label(2), "201–203");
        assert_eq!(mixed.visible(2, 203).collect::<Vec<_>>(), [200, 201, 202]);
    }
}
