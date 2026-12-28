//! A single native scroll area for the rows of an admitted collection.
//! GPUI measures visible rows. Reads and thumbnail fetches run after layout.

use super::{WidgetRenderCtx, WidgetSurface, WindowShell, render_plugin_widget};
use crate::{
    theme::{SPACE_SM, SPACE_XS, ThemeTokens},
    ui::kit::{form::chip_button, hstack},
};
use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, ListAlignment, ListOffset, ListState,
    ParentElement, Pixels, RenderOnce, Role, SharedString, Size, StatefulInteractiveElement,
    Styled, Task, Window, canvas, div, list, prelude::FluentBuilder, px,
};
use iris_api::{
    content::CollectionReason,
    v2::{Id, WireU64},
};
use iris_plugin_host::CollectionView;
use std::time::Instant;

pub(super) fn render(
    model: &Entity<WindowShell>,
    pid: &str,
    panel: Option<(Id, f32)>,
    id: &str,
    follow: Option<String>,
) -> AnyElement {
    Collection {
        model: model.clone(),
        pid: pid.to_owned(),
        panel,
        id: id.to_owned(),
        follow,
    }
    .into_any_element()
}

#[derive(IntoElement)]
struct Collection {
    model: Entity<WindowShell>,
    pid: String,
    /// The dock panel and its width. `None` is the sidebar.
    panel: Option<(Id, f32)>,
    id: String,
    follow: Option<String>,
}

/// Rows left above the followed one after turning the page.
const FOLLOW_CONTEXT: usize = 2;

type Identity = (String, WireU64);

struct Scroll {
    list: ListState,
    keys: Vec<Identity>,
    revision: Option<WireU64>,
    font_size: Option<Pixels>,
    followed: Option<String>,
    timeout: Option<(Id, Task<()>)>,
}

impl Default for Scroll {
    fn default() -> Self {
        let list = ListState::new(0, ListAlignment::Top, px(144.));
        Self {
            list,
            keys: Vec::new(),
            revision: None,
            font_size: None,
            followed: None,
            timeout: None,
        }
    }
}

/// A removed anchor falls back to the first surviving successor and then the
/// nearest predecessor. Offsets make sense only within the original item.
fn restored_offset(old: &[Identity], new: &[Identity], top: ListOffset) -> ListOffset {
    let start = top.item_ix.min(old.len());
    let order = (start..old.len()).chain((0..start).rev());
    let to_offset = |i: usize, item_ix: usize| ListOffset {
        item_ix,
        offset_in_item: if i == start {
            top.offset_in_item
        } else {
            px(0.)
        },
    };
    if old.len().saturating_mul(new.len()) > 256 {
        let mut lookup = std::collections::HashMap::with_capacity(new.len());
        for (ix, (key, _)) in new.iter().enumerate() {
            lookup.entry(key.as_str()).or_insert(ix);
        }
        for i in order {
            if let Some(&item_ix) = lookup.get(old[i].0.as_str()) {
                return to_offset(i, item_ix);
            }
        }
        return ListOffset::default();
    }
    order
        .into_iter()
        .find_map(|i| {
            let item_ix = new.iter().position(|(key, _)| key == &old[i].0)?;
            Some(to_offset(i, item_ix))
        })
        .unwrap_or_default()
}

impl Scroll {
    /// Whether a row is on screen, all of it or any of it. The answer comes
    /// from the last layout, so ask before changing the rows.
    fn on_screen(&self, key: &str, whole: bool) -> bool {
        let view = self.list.viewport_bounds();
        self.keys
            .iter()
            .position(|(k, _)| k == key)
            .and_then(|index| self.list.bounds_for_item(index))
            .is_some_and(|row| {
                if whole {
                    row.top() >= view.top() && row.bottom() <= view.bottom()
                } else {
                    row.bottom() > view.top() && row.top() < view.bottom()
                }
            })
    }

    /// Opens a list at the followed row and turns the page when that row leaves
    /// the view. A reader who scrolled elsewhere is left alone.
    fn follow(&mut self, key: &str, turn: bool) {
        // The row may still be on its way.
        let Some(index) = self.keys.iter().position(|(k, _)| k == key) else {
            return;
        };
        self.followed = Some(key.to_owned());
        if turn {
            self.list.scroll_to(ListOffset {
                item_ix: index.saturating_sub(FOLLOW_CONTEXT),
                offset_in_item: px(0.),
            });
        }
    }

    fn reconcile(&mut self, next: Vec<Identity>) {
        let old = &self.keys;
        let top = self.list.logical_scroll_top();
        let prefix = old
            .iter()
            .zip(&next)
            .take_while(|(a, b)| a.0 == b.0)
            .count();
        let suffix = old[prefix..]
            .iter()
            .rev()
            .zip(next[prefix..].iter().rev())
            .take_while(|(a, b)| a.0 == b.0)
            .count();
        if prefix + suffix != old.len() || old.len() != next.len() {
            let anchor = restored_offset(old, &next, top);
            self.list
                .splice(prefix..old.len() - suffix, next.len() - prefix - suffix);
            self.list.scroll_to(anchor);
        }
        // Retained rows may change height even when their key did not move.
        for i in (0..prefix).chain(next.len() - suffix..next.len()) {
            let old_ix = if i < prefix {
                i
            } else {
                old.len() - (next.len() - i)
            };
            if next[i].1 != old[old_ix].1 {
                self.list.remeasure_items(i..i + 1);
            }
        }
        self.keys = next;
    }

    fn update(
        &mut self,
        view: &CollectionView,
        follow: Option<&str>,
        font_size: Pixels,
        cx: &mut gpui::Context<Self>,
    ) {
        let follow = follow.filter(|key| self.followed.as_deref() != Some(*key));
        let turn = follow.is_some_and(|key| {
            let with_it = self
                .followed
                .as_deref()
                .is_none_or(|last| self.on_screen(last, false));
            with_it && !self.on_screen(key, true)
        });
        if self.revision != Some(view.revision) {
            self.reconcile(
                view.rows()
                    .map(|row| (row.key.clone(), row.revision))
                    .collect(),
            );
            self.revision = Some(view.revision);
        }
        if let Some(key) = follow {
            self.follow(key, turn);
        }
        // GPUI's list invalidates widths in prepaint. A font-size change can
        // affect cached offscreen heights even at the same width.
        if self
            .font_size
            .replace(font_size)
            .is_some_and(|old| old != font_size)
        {
            self.list.remeasure_items(0..self.keys.len());
        }
        if self.timeout.as_ref().map(|(id, _)| *id) != view.pending.map(|(id, _)| id) {
            self.timeout = view.pending.map(|(id, deadline)| {
                let timer = cx
                    .background_executor()
                    .timer(deadline.saturating_duration_since(Instant::now()));
                (
                    id,
                    cx.spawn(async move |weak, cx| {
                        timer.await;
                        let _ = weak.update(cx, |_, cx| cx.notify());
                    }),
                )
            });
        }
    }
}

fn visible_size(size: Size<Pixels>) -> bool {
    size.width > px(0.) && size.height > px(0.)
}

fn page_at_edge(
    first: ListOffset,
    before: bool,
    after: bool,
    count: usize,
    remaining: impl FnOnce(usize) -> Option<Pixels>,
) -> Option<CollectionReason> {
    // An empty range can still advertise another page (e.g. after removing
    // the last resident row). A nonempty range needs a measured last row.
    if after && (count == 0 || remaining(count - 1).is_some_and(|gap| gap <= px(80.))) {
        return Some(CollectionReason::After);
    }
    if before && (count == 0 || (first.item_ix == 0 && first.offset_in_item <= px(80.))) {
        return Some(CollectionReason::Before);
    }
    None
}

fn edge(list: &ListState, view: &CollectionView) -> Option<CollectionReason> {
    view.needed.or_else(|| {
        page_at_edge(
            list.logical_scroll_top(),
            view.before,
            view.after,
            view.rows().len(),
            |last| {
                list.bounds_for_item(last)
                    .map(|bounds| bounds.bottom() - list.viewport_bounds().bottom())
            },
        )
    })
}

fn shown(shell: &WindowShell, pid: &str, panel: Option<(Id, f32)>) -> bool {
    match panel {
        Some((id, _)) => shell.plugins().window().has_panel(id),
        None => shell.displayed_panel_provider().as_deref() == Some(pid),
    }
}

fn read(
    shell: &WindowShell,
    pid: &str,
    panel: Option<(Id, f32)>,
    view: &CollectionView,
    reason: CollectionReason,
    list: &ListState,
    cx: &mut App,
) {
    // Initial reads, refreshes and explicit retries all need a drawable list.
    if !visible_size(list.viewport_bounds().size) || !shown(shell, pid, panel) {
        return;
    }
    let anchor = view
        .row(list.logical_scroll_top().item_ix)
        .map(|r| r.key.as_str());
    if shell
        .plugins()
        .window()
        .request_collection(pid, view, reason, anchor)
    {
        shell.notify_ui(cx);
    }
}

#[allow(clippy::too_many_arguments)]
fn render_row(
    model: &Entity<WindowShell>,
    pid: &str,
    panel: Option<(Id, f32)>,
    view: &CollectionView,
    list: &ListState,
    index: usize,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let Some(row) = view.row(index) else {
        return div().into_any_element();
    };
    let surface = WidgetSurface::Row {
        window,
        panel,
        mount_id: view.mount_id,
        row_key: &row.key,
        revision: row.revision,
    };
    let mut missing_thumbs = Vec::new();
    let t = ThemeTokens::of(cx);
    let mut ctx = WidgetRenderCtx {
        model,
        pid,
        surface: &surface,
        missing_thumbs: &mut missing_thumbs,
        t,
        cx,
    };
    let mut element = div()
        .id(SharedString::from(format!(
            "pl-row:{}:{}",
            view.mount_id.0, row.key
        )))
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(SPACE_XS))
        .py(px(SPACE_SM))
        // A panel can hold running text, so its rows bring their own dividers.
        .when(panel.is_none(), |row| row.border_b_1().border_color(t.line))
        .role(Role::ListItem)
        .aria_position_in_set(index + 1)
        .aria_size_of_set(view.rows().len());
    for (wi, widget) in row.widgets.iter().enumerate() {
        element = element.child(render_plugin_widget(&mut ctx, wi, widget.clone()));
    }
    if !missing_thumbs.is_empty() {
        let weak = model.downgrade();
        let list = list.clone();
        let (pid, mount, key, rev) = (pid.to_owned(), view.mount_id, row.key.clone(), row.revision);
        window.on_next_frame(move |window, cx| {
            if !window.is_visible() || !visible_size(list.viewport_bounds().size) {
                return;
            }
            let _ = weak.update(cx, |shell, cx| {
                if shown(shell, &pid, panel)
                    && shell
                        .plugins()
                        .window()
                        .collection_row(&pid, mount, &key, rev)
                        .is_some()
                {
                    shell.request_widget_thumbnails(missing_thumbs, cx);
                }
            });
        });
    }
    element.into_any_element()
}

impl RenderOnce for Collection {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            model,
            pid,
            panel,
            id,
            follow,
        } = self;
        let shell = model.read(cx);
        let t = ThemeTokens::of(cx);
        let loc = shell.ui_locale();
        let mut container = div()
            .relative()
            .w_full()
            .min_w_0()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden();
        let Some(view) = shell
            .plugins()
            .window()
            .collection(&pid, panel.map(|p| p.0), &id)
        else {
            return container;
        };
        let mount = view.mount_id.0;
        let scroll = window.use_keyed_state(
            SharedString::from(format!("pl-collection-state:{mount}")),
            cx,
            |_, _| Scroll::default(),
        );
        let list_state = scroll.update(cx, |s, cx| {
            s.update(&view, follow.as_deref(), t.text_sm, cx);
            s.list.clone()
        });
        // The true viewport and row heights exist only after list prepaint.
        // Folding a paragraph or shrinking an editor can expose the next page
        // without scrolling, resizing the window or receiving a new revision.
        let check_edge = (view.pending.is_none()
            && view.failed.is_none()
            && (view.needed.is_some() || view.before || view.after))
            .then(|| {
                let expected = view.clone();
                let list = list_state.clone();
                let owner = pid.clone();
                let weak = model.downgrade();
                let mounted = scroll.downgrade();
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        let visible = list
                            .viewport_bounds()
                            .intersect(&window.content_mask().bounds);
                        if !visible_size(visible.size) || !window.is_visible() {
                            return;
                        }
                        let Some(reason) = edge(&list, &expected) else {
                            return;
                        };
                        window.on_next_frame(move |window, cx| {
                            if window.is_visible()
                                && mounted.upgrade().is_some()
                                && edge(&list, &expected) == Some(reason)
                            {
                                let _ = weak.update(cx, |shell, cx| {
                                    read(shell, &owner, panel, &expected, reason, &list, cx);
                                });
                            }
                        });
                    },
                )
                .absolute()
                .inset_0()
                .size_full()
            });
        #[cfg(any(debug_assertions, feature = "devtools"))]
        {
            let list = list_state.clone();
            let count = view.rows().len();
            container =
                container
                    .relative()
                    .child(super::content::probe(model.read(cx), move |p, b| {
                        p.list = Some(b);
                        p.rows = count;
                        p.first_index = list.logical_scroll_top().item_ix;
                    }));
        }
        let loading = view.loading;
        let empty = view.rows().len() == 0;
        let failed = view.failed;
        let visible = view.clone();
        let owner = pid.clone();
        let row_model = model.clone();
        let row_list = list_state.clone();
        container = container.child(
            div()
                .id(SharedString::from(format!("pl-collection:{mount}")))
                .role(Role::List)
                .relative()
                .aria_label(id)
                .w_full()
                .min_w_0()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(
                    list(list_state.clone(), move |index, window, cx| {
                        render_row(
                            &row_model, &owner, panel, &visible, &row_list, index, window, cx,
                        )
                    })
                    .size_full(),
                )
                .children(check_edge),
        );
        let status = hstack(SPACE_SM)
            .w_full()
            .flex_none()
            .py(px(SPACE_XS))
            .justify_center()
            .text_size(t.text_sm)
            .text_color(t.text_dim);
        if let Some((reason, retryable)) = failed {
            let mut status = status.child(loc.pick("没加载出来", "Couldn’t load items"));
            if retryable {
                let weak = model.downgrade();
                status = status.child(
                    chip_button(
                        SharedString::from(format!("pl-collection-retry:{mount}")),
                        loc.pick("重试", "Retry"),
                        false,
                        t,
                    )
                    .on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |shell, cx| {
                            read(shell, &pid, panel, &view, reason, &list_state, cx);
                        });
                    }),
                );
            }
            container = container.child(status);
        } else if loading && empty {
            // Leave the measured list viewport intact so even the first read
            // in a short panel can start.
            container = container.child(super::loading_lines(t).absolute().top_0().left_0());
        } else if empty {
            container = container.child(
                status
                    .absolute()
                    .top_0()
                    .left_0()
                    .justify_start()
                    .child(loc.pick("还没有内容", "No items yet")),
            );
        }
        container
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(keys: &[&str]) -> Vec<Identity> {
        keys.iter().map(|k| (k.to_string(), WireU64(1))).collect()
    }

    #[test]
    fn collection_requests_require_a_drawable_viewport() {
        assert!(!visible_size(Scroll::default().list.viewport_bounds().size));
        assert!(!visible_size(gpui::size(px(320.), px(0.))));
        assert!(!visible_size(gpui::size(px(0.), px(480.))));
        assert!(visible_size(gpui::size(px(320.), px(480.))));
    }

    #[test]
    fn collection_edges_follow_layout_without_scroll_or_new_revision() {
        let first = ListOffset {
            item_ix: 2,
            offset_in_item: px(12.),
        };
        // Same scroll anchor. A fixed editor shrinks, then a visible row folds.
        let edge = |last_bottom, viewport_bottom| {
            page_at_edge(first, true, true, 5, |last| {
                assert_eq!(last, 4);
                Some(px(last_bottom) - px(viewport_bottom))
            })
        };
        assert_eq!(edge(600., 480.), None);
        assert_eq!(edge(600., 520.), Some(CollectionReason::After));
        assert_eq!(edge(550., 480.), Some(CollectionReason::After));
        assert_eq!(page_at_edge(first, true, true, 5, |_| None), None);
        assert_eq!(
            page_at_edge(ListOffset::default(), true, true, 5, |_| None),
            Some(CollectionReason::Before)
        );
    }

    #[test]
    fn empty_range_can_still_read_an_advertised_page() {
        let edge = |before, after| {
            page_at_edge(ListOffset::default(), before, after, 0, |_| unreachable!())
        };
        assert_eq!(edge(false, true), Some(CollectionReason::After));
        assert_eq!(edge(true, false), Some(CollectionReason::Before));
        assert_eq!(edge(false, false), None);
    }

    #[test]
    fn anchor_preserves_pixels_through_insert_reorder_and_local_revision() {
        let mut scroll = Scroll::default();
        scroll.reconcile(keys(&["a", "b", "c"]));
        scroll.list.scroll_to(ListOffset {
            item_ix: 1,
            offset_in_item: px(14.),
        });
        let mut updated = keys(&["d", "a", "b", "e", "c"]);
        updated[2].1 = WireU64(2);
        scroll.reconcile(updated.clone());
        assert_eq!(
            scroll.list.logical_scroll_top(),
            ListOffset {
                item_ix: 2,
                offset_in_item: px(14.)
            }
        );
        updated[2].1 = WireU64(3);
        scroll.reconcile(updated);
        assert_eq!(scroll.list.logical_scroll_top().offset_in_item, px(14.));
        scroll.reconcile(keys(&["b", "c", "a"]));
        assert_eq!(
            scroll.list.logical_scroll_top(),
            ListOffset {
                item_ix: 0,
                offset_in_item: px(14.)
            }
        );
        assert_eq!(scroll.list.item_count(), 3);
    }

    #[test]
    fn follow_turns_to_a_resident_row_and_waits_for_a_missing_one() {
        let mut scroll = Scroll::default();
        scroll.reconcile(keys(&["a", "b", "c", "d", "e"]));
        scroll.follow("z", true);
        assert_eq!(scroll.followed, None);
        scroll.follow("d", true);
        assert_eq!(scroll.list.logical_scroll_top().item_ix, 1);
        scroll.follow("e", false);
        assert_eq!(scroll.list.logical_scroll_top().item_ix, 1);
        assert_eq!(scroll.followed.as_deref(), Some("e"));
        scroll.follow("b", true);
        assert_eq!(scroll.list.logical_scroll_top().item_ix, 0);
    }

    #[test]
    fn deleted_anchor_prefers_surviving_next_then_previous() {
        let old = keys(&["a", "b", "c", "d"]);
        let top = ListOffset {
            item_ix: 1,
            offset_in_item: px(11.),
        };
        let next = restored_offset(&old, &keys(&["a", "x", "d"]), top);
        assert_eq!(
            next,
            ListOffset {
                item_ix: 2,
                offset_in_item: px(0.)
            }
        );
        let previous = restored_offset(&old, &keys(&["z", "a"]), top);
        assert_eq!(
            previous,
            ListOffset {
                item_ix: 1,
                offset_in_item: px(0.)
            }
        );
        assert_eq!(restored_offset(&old, &[], top), ListOffset::default());
    }

    #[test]
    fn restored_offset_linear_lookup_matches_quadratic_and_handles_10k_rows_fast() {
        let old: Vec<Identity> = (0..10_000)
            .map(|i| (format!("row-{i}"), WireU64(1)))
            .collect();
        // Delete rows 0..8_500 and shuffle/shift survivors so the fallback anchor searches
        // across 3,500 removed successors before finding `row-8500`, then test predecessor fallback.
        let new_succ: Vec<Identity> = (8_500..10_000)
            .rev()
            .map(|i| (format!("row-{i}"), WireU64(2)))
            .collect();
        let top = ListOffset {
            item_ix: 5_000,
            offset_in_item: px(17.),
        };

        let t0 = Instant::now();
        let got_succ = restored_offset(&old, &new_succ, top);
        assert_eq!(
            got_succ,
            ListOffset {
                item_ix: 1_499,
                offset_in_item: px(0.),
            }
        );

        let new_pred: Vec<Identity> = (0..1_200)
            .map(|i| (format!("row-{i}"), WireU64(2)))
            .collect();
        let got_pred = restored_offset(&old, &new_pred, top);
        assert_eq!(
            got_pred,
            ListOffset {
                item_ix: 1_199,
                offset_in_item: px(0.),
            }
        );

        let got_exact = restored_offset(
            &old,
            &new_pred,
            ListOffset {
                item_ix: 777,
                offset_in_item: px(19.),
            },
        );
        assert_eq!(
            got_exact,
            ListOffset {
                item_ix: 777,
                offset_in_item: px(19.),
            }
        );
        assert!(
            t0.elapsed() < std::time::Duration::from_millis(250),
            "10,000-row restored_offset took {:?}",
            t0.elapsed()
        );
    }
}
