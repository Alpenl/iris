//! Host controls for the catalog visit owned by the visible page.
use super::super::PageTarget;
use super::{
    IrisWindow, ItemBindContext, LayoutNodeCtx, WindowShell, grid::catalog_item, host_button,
};
use crate::ui::kit::text_field::{TextFieldSpec, render_text_field};
use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_api::{CatalogSource, ViewAction, ViewNode};
use iris_app::{
    CatalogEntryKey, CatalogVisitEntry, NewCatalogVisit, sidebar_pages::episode_number,
};
use std::{collections::BTreeSet, rc::Rc};

pub(super) fn ensure_fixed(
    ctx: &LayoutNodeCtx<'_>,
    src: &CatalogSource,
    cx: &mut Context<IrisWindow>,
) -> Option<u64> {
    let pid = &ctx.rctx.plugin_id;
    let shell = ctx.model.read(cx);
    if let Some(v) = shell.plugins().catalog_visits.fixed_visit(pid, src) {
        return Some(v.visit_id);
    }
    let installation = shell.plugins().plugin_identity(pid)?.0.to_owned();
    let spec = NewCatalogVisit {
        plugin_id: pid.clone(),
        provider_installation_id: installation,
        source_id: src.source_id.clone(),
        folder_id: src.folder_id.clone(),
        tab_label: src.source_id.clone(),
        ..Default::default()
    };
    let src = src.clone();
    let weak = ctx.model.downgrade();
    let pages = ctx.rctx.page_target();
    cx.defer(move |cx| {
        let _ = weak.update(cx, |shell, cx| {
            if shell
                .app
                .active_custom_workbench()
                .is_none_or(|wb| pages.read(wb, |_| ()).is_none())
                || shell
                    .plugins()
                    .catalog_visits
                    .fixed_visit(&spec.plugin_id, &src)
                    .is_some()
            {
                return;
            }
            let vid = shell.app.plugins_mut().catalog_visits.open_fixed(spec, src);
            shell.browse_workbench_visit(vid, None, cx);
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
    let v = ctx.model.read(cx).plugins().catalog_visits.visit(id)?;
    Some(ItemBindContext {
        item_name: v.tab_label.clone(),
        source_plugin_id: Some(v.plugin_id.clone()),
        source_id: Some(v.source_id.clone()),
        source_installation_id: Some(v.provider_installation_id.clone()),
        visit_id: Some(id),
        entry_key: None,
        is_folder: true,
    })
}

fn change_page(
    shell: &mut WindowShell,
    pages: &PageTarget,
    spec: NewCatalogVisit,
    dest: Option<&str>,
    folder: Option<CatalogVisitEntry>,
    window: &mut Window,
    cx: &mut Context<WindowShell>,
) {
    let Some(page) = pages.current(shell) else {
        return;
    };
    if shell
        .plugins()
        .plugin_identity(&spec.plugin_id)
        .is_none_or(|(owner, _)| owner != spec.provider_installation_id)
    {
        return;
    }
    let id = if let Some(old) = page.visit_id {
        shell
            .app
            .plugins_mut()
            .catalog_visits
            .open_refinement(old, spec)
    } else {
        shell.app.plugins_mut().catalog_visits.open_visit(spec)
    };
    let selected = folder.as_ref().map(|e| e.key.clone());
    shell
        .app
        .plugins_mut()
        .catalog_visits
        .visit_mut(id)
        .unwrap()
        .folder = folder;
    if let Some(dest) = dest {
        shell.navigate_workbench_to(pages, dest, Some(id), selected, window, cx);
    } else if let Some(wb) = shell.app.active_custom_workbench_mut() {
        pages.update(wb, |p| p.replace_visit(id, selected));
        shell.workbench_page_changed(window, cx);
        if let Some(old) = page.visit_id
            && shell.app.active_custom_workbench().and_then(|wb| {
                pages.read(wb, |state| {
                    state
                        .back_stack()
                        .iter()
                        .chain(state.forward_stack())
                        .all(|entry| entry.visit_id != Some(old))
                })
            }) == Some(true)
        {
            shell.app.plugins_mut().catalog_visits.close_visit(old);
        }
    }
    shell.browse_workbench_visit(id, None, cx);
    shell.notify_ui(cx);
}

pub(super) fn render(
    ctx: &LayoutNodeCtx<'_>,
    node: &ViewNode,
    window: &mut Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let model = ctx.model;
    let pages = ctx.rctx.page_target();
    let t = ctx.rctx.tokens;
    let fixed = match node {
        ViewNode::SearchField {
            source: Some(src), ..
        } => Some(ensure_fixed(ctx, src, cx)),
        _ => None,
    };
    let shell = model.read(cx);
    let visit = match fixed {
        Some(id) => id.and_then(|id| shell.plugins().catalog_visits.visit(id)),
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
                    let Some(v) = shell.plugins().catalog_visits.visit(id) else {
                        return;
                    };
                    let mut spec = v.request();
                    let value = shell.form_value(&submit).trim();
                    if value.len() > 4096 {
                        return;
                    }
                    spec.query = (!value.is_empty()).then(|| value.to_owned());
                    change_page(shell, &pages, spec, Some(&target), None, window, cx);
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
            let mut list = div().w_full().flex().flex_col().gap(px(4.));
            let origin = Rc::new(v.request());
            for (index, f) in v.filters.iter().enumerate() {
                let mut strip = div()
                    .id(gpui::SharedString::from(format!("{key}-{index}")))
                    .flex()
                    .gap(px(4.))
                    .items_center()
                    .overflow_x_scroll()
                    .child(f.label.clone());
                let selected = v.filter.get(&f.id).or(f.selected.as_ref());
                for (j, option) in f.options.iter().enumerate() {
                    let field = f.id.clone();
                    let value = option.value.clone();
                    let pages = pages.clone();
                    let active = selected == Some(&value);
                    let origin = origin.clone();
                    strip = strip.child(
                        host_button(
                            model,
                            t,
                            gpui::SharedString::from(format!("{key}-{index}-{j}")),
                            option.label.clone(),
                            !active || !f.required,
                            move |shell, w, cx| {
                                let Some(v) = pages.visit(shell) else {
                                    return;
                                };
                                let Some(spec) = v.filter_request(&origin, &field, &value) else {
                                    return;
                                };
                                change_page(shell, &pages, spec, None, v.folder.clone(), w, cx);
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
            let labels = v
                .siblings
                .iter()
                .map(|season| {
                    season.badge.as_ref().map_or_else(
                        || season.name.clone(),
                        |badge| format!("{} · {badge}", season.name),
                    )
                })
                .collect();
            picker(
                ctx,
                key,
                labels,
                active,
                false,
                cx,
                move |index, shell, w, cx| {
                    let Some(v) = pages
                        .visit(shell)
                        .filter(|v| v.visit_id == id && v.page_generation() == generation)
                    else {
                        return;
                    };
                    let Some(entry) = v.siblings.get(index).cloned() else {
                        return;
                    };
                    let mut spec = v.request();
                    spec.folder_id = Some(entry.id.clone());
                    spec.tab_label = entry.name.clone();
                    spec.query = None;
                    spec.filter.clear();
                    let key =
                        CatalogEntryKey::new(&v.provider_installation_id, &v.source_id, &entry.id);
                    change_page(
                        shell,
                        &pages,
                        spec,
                        None,
                        Some(CatalogVisitEntry { key, entry }),
                        w,
                        cx,
                    );
                },
            )
        }
        ViewNode::NumberGrid { target, .. } => episodes(ctx, id, target.clone(), window, cx),
        _ => div().into_any_element(),
    }
}

/// Short lists fit inline. A constrained viewport keeps one selected label
/// visible and expands a bounded, scrollable set of choices on demand.
fn picker(
    ctx: &LayoutNodeCtx<'_>,
    key: gpui::SharedString,
    labels: Vec<String>,
    active: usize,
    ranges: bool,
    cx: &gpui::App,
    choose: impl Fn(usize, &mut WindowShell, &mut Window, &mut Context<WindowShell>) + Clone + 'static,
) -> AnyElement {
    let t = ctx.rctx.tokens;
    let model = ctx.model;
    let shell = model.read(cx);
    let loc = shell.ui_locale();
    let compact = if ranges {
        labels.len() as f32 * 94. > ctx.allocated_w
    } else {
        labels.len() > 3
    };
    let open = shell.workbench_ui.catalog_picker.as_ref() == Some(&key);
    let mut root = div()
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .min_w_0()
        .gap(px(4.));
    let mut row = div().id(key.clone()).w_full().min_w_0().flex().gap(px(5.));
    if compact {
        let toggle = key.clone();
        let header = host_button(
            model,
            t,
            gpui::SharedString::from(format!("{key}-toggle")),
            format!("{} {}", labels[active], if open { "▴" } else { "▾" }),
            true,
            move |shell, _, cx| {
                shell.workbench_ui.catalog_picker = (!open).then(|| toggle.clone());
                shell.notify_ui(cx);
            },
        )
        .aria_expanded(open)
        .flex_1();
        let mut head = div().flex().w_full().min_w_0().gap(px(4.));
        if ranges {
            let step = |index: usize, label: &'static str| {
                let choose = choose.clone();
                host_button(
                    model,
                    t,
                    gpui::SharedString::from(format!("{key}-{label}")),
                    label,
                    index != active,
                    move |shell, w, cx| {
                        shell.workbench_ui.catalog_picker = None;
                        choose(index, shell, w, cx)
                    },
                )
                .flex_none()
            };
            head = head
                .child(step(
                    active.saturating_sub(1),
                    loc.pick("上一段", "Previous"),
                ))
                .child(header)
                .child(step(
                    (active + 1).min(labels.len() - 1),
                    loc.pick("下一段", "Next"),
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
    for (i, label) in labels.into_iter().enumerate() {
        let choose = choose.clone();
        row = row.child(
            host_button(
                model,
                t,
                gpui::SharedString::from(format!("{key}-{i}")),
                label,
                i != active,
                move |shell, w, cx| {
                    shell.workbench_ui.catalog_picker = None;
                    choose(i, shell, w, cx)
                },
            )
            .flex_none()
            .aria_toggled((i == active).into())
            .when(i == active, |b| b.border_color(t.accent)),
        );
    }
    root.child(row).into_any_element()
}

fn episodes(
    ctx: &LayoutNodeCtx<'_>,
    id: u64,
    target: Option<String>,
    window: &Window,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let model = ctx.model;
    let pages = ctx.rctx.page_target();
    let shell = model.read(cx);
    let t = ctx.rctx.tokens;
    let loc = shell.ui_locale();
    let v = shell.plugins().catalog_visits.visit(id).unwrap();
    if let Some(cursor) = v.episode_page_cursor().map(String::from) {
        let weak = model.downgrade();
        cx.defer(move |cx| {
            let _ = weak.update(cx, |s, cx| {
                if s.plugins()
                    .catalog_visits
                    .visit(id)
                    .and_then(|v| v.episode_page_cursor())
                    == Some(&cursor)
                {
                    s.browse_workbench_visit(id, Some(cursor), cx);
                }
            });
        });
    }
    let shell = model.read(cx);
    let v = shell.plugins().catalog_visits.visit(id).unwrap();
    let current = shell
        .plugins()
        .active_stream_meta()
        .filter(|m| m.matches_source(Some(&v.plugin_id), Some(&v.source_id)))
        .and_then(|m| m.entry_id.as_deref());
    // Only a pinned catalog can be collected again without mixing episodes from
    // different snapshots. Other sources supply their playlist when resolving.
    let play_action = if v.has_stable_revision() {
        ViewAction::PlayGroup
    } else {
        ViewAction::PlayEntry
    };
    const EPISODE_SEGMENT: usize = 100;
    let total_entries = v.entries.len().min(2000);
    let numbers = {
        let stamp = (v.visit_id, v.page_generation(), v.entries.len());
        let mut cache = shell.workbench_ui.episode_numbers.borrow_mut();
        if let Some((cid, cgen, clen, cached)) = cache.as_ref()
            && (*cid, *cgen, *clen) == stamp
        {
            cached.clone()
        } else {
            let parsed = v
                .entries
                .iter()
                .map(|e| episode_number(&e.entry.name).filter(|n| *n > 0))
                .collect::<Option<Vec<_>>>()
                .map(Rc::<[u32]>::from);
            *cache = Some((stamp.0, stamp.1, stamp.2, parsed.clone()));
            parsed
        }
    };
    let mut result = div()
        .w_full()
        .min_h_0()
        .flex_1()
        .flex()
        .flex_col()
        .gap(px(6.));
    let mut segment = None;
    let mut pos_range = 0..total_entries;
    if let Some(nums) = numbers.as_deref() {
        let groups = nums.iter().map(|n| (n - 1) / 100).collect::<BTreeSet<_>>();
        let playing = v
            .entries
            .iter()
            .position(|e| Some(e.entry.playback_id()) == current)
            .map(|i| nums[i]);
        let watched = v
            .entries
            .iter()
            .zip(nums.iter())
            .filter(|(e, _)| e.entry.watched_ratio.is_some_and(|r| r > 0.))
            .map(|(_, n)| *n)
            .max();
        segment = v
            .episode_segment
            .filter(|n| groups.contains(n))
            .or_else(|| playing.or(watched).map(|n| (n - 1) / 100))
            .or_else(|| groups.first().copied());
        if groups.len() > 1 {
            let groups = groups.into_iter().collect::<Vec<_>>();
            let last = nums.iter().copied().max().unwrap_or_default();
            let labels = groups
                .iter()
                .map(|g| {
                    format!(
                        "{}–{}",
                        g * 100 + 1,
                        (g * 100).saturating_add(100).min(last)
                    )
                })
                .collect();
            let active = groups.iter().position(|&g| segment == Some(g)).unwrap_or(0);
            let target_page = pages.clone();
            let groups = Rc::new(groups);
            let bar = picker(
                ctx,
                ctx.rctx.element_id("episode-groups", &id.to_string()),
                labels,
                active,
                true,
                cx,
                move |index, shell, _, cx| {
                    if target_page.visit(shell).is_some_and(|v| v.visit_id == id)
                        && let Some(v) = shell.app.plugins_mut().catalog_visits.visit_mut(id)
                    {
                        v.episode_segment = Some(groups[index]);
                        v.jump = None;
                        shell.notify_ui(cx);
                    }
                },
            );
            let field = crate::ui::state::catalog_field(pages.instance.0, id, "jump");
            let submit = field.clone();
            let pages = pages.clone();
            let target = target.clone();
            let enter = Rc::new(
                move |shell: &mut WindowShell, w: &mut Window, cx: &mut Context<WindowShell>| {
                    let Ok(n) = shell.form_value(&submit).trim().parse::<u32>() else {
                        return;
                    };
                    let Some(v) = pages.visit(shell).filter(|v| v.visit_id == id) else {
                        return;
                    };
                    let Some(row) = v
                        .entries
                        .iter()
                        .find(|e| n != 0 && episode_number(&e.entry.name) == Some(n))
                    else {
                        shell.show_toast(
                            match loc {
                                iris_core::locale::UiLocale::En => format!("No episode {n}"),
                                _ => format!("没有第 {n} 集"),
                            },
                            cx,
                        );
                        return;
                    };
                    let item = catalog_item(v, row);
                    let play = v.jump == Some(n);
                    let v = shell
                        .app
                        .plugins_mut()
                        .catalog_visits
                        .visit_mut(id)
                        .unwrap();
                    v.episode_segment = Some((n - 1) / 100);
                    v.jump = Some(n);
                    if play {
                        v.episode_segment = None;
                        v.jump = None;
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
            result = result.child(bar).child(render_text_field(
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
    } else if total_entries > EPISODE_SEGMENT {
        let seg_count = total_entries.div_ceil(EPISODE_SEGMENT) as u32;
        let playing_seg = v.entries[..total_entries]
            .iter()
            .position(|e| Some(e.entry.playback_id()) == current)
            .map(|i| (i / EPISODE_SEGMENT) as u32);
        let watched_seg = v.entries[..total_entries]
            .iter()
            .rposition(|e| e.entry.watched_ratio.is_some_and(|r| r > 0.))
            .map(|i| (i / EPISODE_SEGMENT) as u32);
        let active_seg = v
            .episode_segment
            .filter(|&s| s < seg_count)
            .or(playing_seg)
            .or(watched_seg)
            .unwrap_or(0);
        let labels = (0..seg_count)
            .map(|g| {
                let first = g as usize * EPISODE_SEGMENT + 1;
                let last = ((g as usize + 1) * EPISODE_SEGMENT).min(total_entries);
                format!("{first}–{last}")
            })
            .collect();
        let target_page = pages.clone();
        let bar = picker(
            ctx,
            ctx.rctx.element_id("episode-groups", &id.to_string()),
            labels,
            active_seg as usize,
            true,
            cx,
            move |index, shell, _, cx| {
                if target_page.visit(shell).is_some_and(|v| v.visit_id == id)
                    && let Some(v) = shell.app.plugins_mut().catalog_visits.visit_mut(id)
                {
                    v.episode_segment = Some(index as u32);
                    v.jump = None;
                    shell.notify_ui(cx);
                }
            },
        );
        result = result.child(bar);
        let start = active_seg as usize * EPISODE_SEGMENT;
        pos_range = start..(start + EPISODE_SEGMENT).min(total_entries);
    }
    let mut cells = div()
        .id(("episodes", id as usize))
        .w_full()
        .min_h_0()
        .flex_1()
        .overflow_y_scroll()
        .flex()
        .flex_wrap()
        .content_start()
        .gap(px(5.));
    for i in pos_range {
        let entry = &v.entries[i];
        let n = numbers.as_deref().map(|nums| nums[i]);
        if n.is_some_and(|n| Some((n - 1) / 100) != segment) {
            continue;
        }
        let selected = Some(entry.entry.playback_id()) == current || (n.is_some() && n == v.jump);
        let label = n.map_or_else(|| entry.entry.name.clone(), |n| n.to_string());
        let pages = pages.clone();
        let target = target.clone();
        let item = catalog_item(v, entry);
        let generation = v.page_generation();
        cells = cells.child(
            host_button(
                model,
                t,
                ("episode", i),
                label,
                entry.entry.is_playable(),
                move |shell, w, cx| {
                    if !pages
                        .visit(shell)
                        .is_some_and(|v| v.visit_id == id && v.page_generation() == generation)
                    {
                        return;
                    }
                    if let Some(v) = shell.app.plugins_mut().catalog_visits.visit_mut(id) {
                        v.episode_segment = None;
                        v.jump = None;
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
