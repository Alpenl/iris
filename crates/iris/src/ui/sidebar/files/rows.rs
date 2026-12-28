//! Virtualized Files rows for
//! subfolders, media items with thumbnails/badges/actions/favorite stars, and `LoadMore`.

use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    AnyElement, App, ClickEvent, ElementId, Entity, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, SharedString, StatefulInteractiveElement, Styled, Window,
    prelude::FluentBuilder, px,
};
use iris_api::v2::{Id, source::SourceEntry};
use iris_app::catalog::CatalogItemKey;
use iris_app::{DirRow, UiLocale};
use iris_core::catalog::{CatalogItem, CatalogItemKind};
use iris_core::library::Kind;
use iris_core::media_uri::MediaUri;
use iris_core::player::format_time;
use iris_core::settings::SidebarRowDensity;

use super::super::menu::{self, Menu};
use crate::assets::Icon;
use crate::theme::{SPACE_XS, ThemeTokens};
use crate::ui::WindowShell;
use crate::ui::context_menu::ContextTarget;
use crate::ui::kit::IconSize;
use crate::ui::kit::list_row::{
    FolderCover, FolderRowSpec, MediaRowSpec, folder_row, media_row, row_action_icon,
    with_kb_focus_ring,
};
use crate::ui::kit::{
    Button, badge_pill, ellipsis_text, hstack, icon, stable_element_id, stable_ui_hash, text_label,
    tip,
};
use crate::ui::views::model_listener;

const LOAD_MORE_PAD_X: f32 = 10.;
const LOAD_MORE_GAP: f32 = 6.;

pub(super) struct DirRowCtx {
    pub(super) generation: u64,
    pub(super) current_row: Option<usize>,
    pub(super) view: Option<Id>,
    pub(super) focused_ix: Option<usize>,
    pub(super) density: SidebarRowDensity,
    pub(super) row_h: f32,
    pub(super) loc: UiLocale,
    pub(super) t: ThemeTokens,
}

pub(super) fn item_meta_with_description(
    item: &CatalogItem,
    description: Option<&str>,
) -> Option<SharedString> {
    let sub = entry_text(item.subtitle.as_deref()).or_else(|| entry_text(description));
    let dur = item
        .duration
        .filter(|d| d.is_finite() && *d > 0.)
        .map(format_time);
    match (sub, dur) {
        (Some(sub), Some(dur)) => Some(format!("{sub} · {dur}").into()),
        (Some(sub), None) => Some(sub.into()),
        (None, Some(dur)) => Some(dur.into()),
        (None, None) => None,
    }
}

fn entry_text(text: Option<&str>) -> Option<&str> {
    text.map(str::trim).filter(|s| !s.is_empty())
}

/// Pointer callbacks also expire when navigation supersedes the rendered view.
pub(super) struct RowTarget {
    id: u64,
    generation: u64,
    item: CatalogItemKey,
}

impl RowTarget {
    pub(super) fn new(item: &CatalogItem, generation: u64) -> Rc<Self> {
        // GPUI retains pending presses by ID. Aliases can share a playback URI,
        // and a refresh can reuse a row for a different target.
        Rc::new(Self {
            id: stable_ui_hash((generation, &item.uri, &item.source_row, item.media_kind())),
            generation,
            item: CatalogItemKey::new(item),
        })
    }

    fn resolve<'a>(&self, model: &'a WindowShell) -> Option<&'a CatalogItem> {
        let catalog = model.catalog();
        if self.generation != catalog.dir_generation() {
            return None;
        }
        self.item.resolve(catalog).map(|(_, item)| item)
    }

    pub(super) fn action_id(
        &self,
        prefix: &'static str,
        view: Option<Id>,
        action: &str,
    ) -> ElementId {
        stable_element_id(prefix, (self.id, view.map(|id| id.0), action))
    }

    fn live_entry<'a>(
        &self,
        m: &'a WindowShell,
        view: Id,
    ) -> Option<(&'a CatalogItem, &'a SourceEntry)> {
        if m.plugins().live_browse_view(m.catalog().visible_source()?) != Some(view) {
            return None;
        }
        let item = self.resolve(m)?;
        let entry = m
            .plugins()
            .source_entry_for_target(item.row_uri(), &item.uri)?;
        Some((item, entry))
    }

    fn open(
        self: Rc<Self>,
        model: &Entity<WindowShell>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        model_listener(model, move |this, _, _, cx| {
            if let Some(current) = self.resolve(this).cloned() {
                this.catalog_ui.sidebar_kb_active = false;
                this.activate_directory_item(current, cx);
            }
        })
    }

    fn menu(
        self: Rc<Self>,
        model: &Entity<WindowShell>,
    ) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
        model_listener(model, move |this, ev: &MouseDownEvent, w, cx| {
            let Some(item) = self.resolve(this) else {
                return;
            };
            let (catalog_row, folder_id) = match &item.kind {
                CatalogItemKind::Folder { folder_id } => (None, folder_id.clone()),
                CatalogItemKind::Media(_) => (Some(Box::new(item.row_uri().clone())), None),
            };
            let target = ContextTarget::Media {
                uri: item.uri.clone(),
                catalog_row,
                title: item.name.clone(),
                kind: item.media_kind(),
                folder_id,
            };
            this.panels.menu = None;
            this.open_context_menu_at(ev.position, target, w, cx);
        })
    }
}

fn entry_action_buttons(
    model: &Entity<WindowShell>,
    target: &Rc<RowTarget>,
    entry: Option<&SourceEntry>,
    ctx: &DirRowCtx,
    cx: &App,
) -> Vec<AnyElement> {
    let Some((view, entry)) = ctx.view.zip(entry) else {
        return Vec::new();
    };
    let t = ctx.t;
    let play_folder = entry.kind == iris_api::SourceEntryKind::Folder && entry.is_playable();
    if !play_folder && entry.actions.is_empty() {
        return vec![];
    }
    let trigger = Button::compact_icon(
        target.action_id("dir-entry-options", Some(view), "more"),
        Icon::More,
        t,
    )
    .tooltip(tip(ctx.loc.pick("更多操作", "More Actions"), None));
    vec![
        menu::popup(
            model,
            Menu::Entry(stable_ui_hash((target.id, view))),
            trigger,
            cx,
            || {
                let mut buttons = crate::ui::kit::vstack(0.);
                if play_folder {
                    let target = target.clone();
                    buttons = buttons.child(
                        menu::item(
                            target.action_id("dir-folder-play", Some(view), "play"),
                            ctx.loc.pick("播放文件夹", "Play Folder"),
                            t,
                        )
                        .on_click(model_listener(model, move |this, _, _, cx| {
                            let Some((current, entry)) = target.live_entry(this, view) else {
                                return;
                            };
                            if entry.kind != iris_api::SourceEntryKind::Folder
                                || !entry.is_playable()
                            {
                                return;
                            }
                            let MediaUri::Plugin {
                                plugin_id,
                                source_id,
                                entry_id,
                            } = &target.item.uri
                            else {
                                return;
                            };
                            let title = current.name.clone();
                            this.open_plugin_item(
                                iris_app::ResolveEntryParams {
                                    plugin_id,
                                    source_id,
                                    entry_id,
                                    title: Some(title),
                                    variant: None,
                                },
                                None,
                                None,
                                cx,
                            );
                            this.dismiss_floating_sidebar_if_open(cx);
                        }))
                        .into_any_element(),
                    );
                }
                for action in &entry.actions {
                    let target = target.clone();
                    let aid = SharedString::from(&action.id);
                    buttons = buttons.child(
                        menu::item(
                            target.action_id("dir-entry-act", Some(view), &aid),
                            action.label.clone(),
                            t,
                        )
                        .on_click(model_listener(
                            model,
                            move |this, _, w, cx| {
                                let Some((_, entry)) = target.live_entry(this, view) else {
                                    return;
                                };
                                if !entry.actions.iter().any(|a| a.id == aid.as_str()) {
                                    return;
                                }
                                let Some(source) = this.catalog().visible_plugin_source() else {
                                    return;
                                };
                                let MediaUri::Plugin {
                                    plugin_id,
                                    source_id,
                                    ..
                                } = &target.item.uri
                                else {
                                    return;
                                };
                                let entry_id = entry.id.clone();
                                this.invoke_plugin_source_entry_action(
                                    plugin_id,
                                    source_id,
                                    source.folder_id.clone(),
                                    &entry_id,
                                    &aid,
                                    w,
                                    cx,
                                );
                            },
                        )),
                    );
                }
                buttons.when(play_folder, |d| {
                    d.child(
                        menu::item(
                            target.action_id("dir-folder-context", Some(view), "actions"),
                            ctx.loc.pick("文件夹操作…", "Folder Actions…"),
                            t,
                        )
                        .on_left_down(target.clone().menu(model)),
                    )
                })
            },
        )
        .into_any_element(),
    ]
}

fn favorite_star(
    model: &Entity<WindowShell>,
    target: Rc<RowTarget>,
    is_fav: bool,
    t: ThemeTokens,
) -> AnyElement {
    let glyph = if is_fav { Icon::StarFill } else { Icon::Star };
    row_action_icon(
        target.action_id(
            "dir-fav",
            None,
            if is_fav { "unfavorite" } else { "favorite" },
        ),
        glyph,
        is_fav,
        false,
        t,
    )
    .on_click(model_listener(model, move |this, _, _, cx| {
        if target.resolve(this).is_none()
            || this.catalog().store().is_favorite(&target.item.uri) != is_fav
        {
            return;
        }
        this.app.toggle_favorite(&target.item.uri);
        let wid = this.window_id;
        cx.defer(move |cx| {
            crate::ui::window_manager::WindowManager::broadcast_store_sync(wid, cx);
        });
        if !this.catalog().is_favorite_scan_in_flight() {
            this.catalog_ui.favorite_scan = None;
        }
        this.scan_visible_favorites(cx);
        this.notify_ui(cx);
    }))
    .into_any_element()
}

/// Records painted directory covers for the `interaction` debug probe. A virtualized list can
/// prepare rows outside its viewport, so count only rows that intersect the scroll mask.
#[cfg(any(debug_assertions, feature = "devtools"))]
fn with_cover_probe(
    row: gpui::Stateful<gpui::Div>,
    m: &WindowShell,
    ix: usize,
    cover_id: Option<usize>,
) -> gpui::Stateful<gpui::Div> {
    row.when_some(cover_id, |row, id| {
        let covers = m.chrome.probes.directory_covers.clone();
        row.child(
            gpui::canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let visible = bounds.intersect(&window.content_mask().bounds);
                    if f32::from(visible.size.width) > 0. && f32::from(visible.size.height) > 0. {
                        covers.borrow_mut().push((ix, id));
                    }
                },
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
    })
}

/// A folder and a media row share the same directory identity, metadata and
/// thumbnail request. Only media rows can be dragged to the queue.
fn item_row(
    model: &Entity<WindowShell>,
    ix: usize,
    item: &CatalogItem,
    ctx: &DirRowCtx,
    missing_thumbs: &mut Vec<MediaUri>,
    missing_local_video_thumbs: &mut Vec<PathBuf>,
    cx: &App,
) -> AnyElement {
    let m = model.read(cx);
    let t = ctx.t;
    let target = RowTarget::new(item, ctx.generation);
    let entry = m
        .plugins()
        .source_entry_for_target(item.row_uri(), &item.uri);
    let description = entry.and_then(|e| entry_text(e.description.as_deref()));
    let badge = entry
        .and_then(|e| entry_text(e.badge.as_deref()))
        .map(|label| badge_pill(label, false, t, cx).into_any_element());
    let actions = entry_action_buttons(model, &target, entry, ctx, cx);
    let folder_cover = item.is_folder() && entry.is_some_and(|e| e.thumbnail.is_some());
    let thumbnail = match &item.uri {
        MediaUri::Local(path)
            if item.media_kind() == Some(Kind::Video)
                && !iris_core::library::is_slow_network_path(path) =>
        {
            let thumb = m.cached_local_video_thumbnail(path);
            if thumb.is_none() && m.needs_local_video_thumbnail(path) {
                missing_local_video_thumbs.push(path.clone());
            }
            thumb
        }
        MediaUri::Plugin { .. } if !item.is_folder() || folder_cover => {
            let thumb = m.cached_plugin_thumbnail(item.row_uri());
            if thumb.is_none() && m.needs_plugin_thumbnail(item.row_uri()) {
                missing_thumbs.push(item.row_uri().clone());
            }
            thumb
        }
        _ => None,
    };
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let cover_id = thumbnail.as_ref().map(|image| image.id.0);
    let title = SharedString::from(&item.name);
    let kb_focused = ctx.focused_ix == Some(ix);
    let density = ctx.density;
    let row = match item.kind {
        CatalogItemKind::Folder { .. } => {
            let cover = match thumbnail {
                Some(image) => FolderCover::Ready(image),
                None if folder_cover => FolderCover::Loading,
                None => FolderCover::None,
            };
            let spec = FolderRowSpec {
                is_up: false,
                title,
                subtitle: entry_text(item.subtitle.as_deref())
                    .or(description)
                    .map(SharedString::from),
                cover,
                badge,
                actions,
                kb_focused,
                density,
            };
            folder_row(("dir-folder", target.id), spec, t, cx).when(density.is_comfortable(), |d| {
                d.child(text_label("›", t.text_sm, t.text_faint).flex_none())
            })
        }
        CatalogItemKind::Media(kind) => {
            let store = m.catalog().store();
            let star = favorite_star(model, target.clone(), store.is_favorite(&item.uri), t);
            let trailing = if badge.is_none() && actions.is_empty() {
                star
            } else {
                hstack(SPACE_XS)
                    .flex_none()
                    .children(badge)
                    .children(actions)
                    .child(star)
                    .into_any_element()
            };
            let spec = MediaRowSpec {
                thumbnail,
                kind,
                title,
                meta: item_meta_with_description(item, description),
                is_current: ctx.current_row == Some(ix),
                kb_focused,
                is_live: item.is_live,
                progress: (ctx.current_row == Some(ix))
                    .then(|| super::super::playback_ratio(m))
                    .flatten()
                    .or_else(|| store.progress_ratio(&item.uri))
                    .or_else(|| entry.and_then(|e| e.watched_ratio)),
                trailing: Some(trailing),
                density,
            };
            media_row(("dir-media", target.id), spec, t, cx).when_some(
                iris_core::catalog::QueueItem::from_catalog_item(item),
                |row, q| super::super::queue::draggable(row, q, item.row_uri(), m),
            )
        }
    };
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let row = with_cover_probe(row, m, ix, cover_id);
    let row = if let Some(view) = ctx.view
        && entry.is_some_and(|e| e.kind == iris_api::SourceEntryKind::Folder && e.is_playable())
    {
        let folder = target.clone();
        row.on_mouse_down(
            MouseButton::Right,
            model_listener(model, move |s, _, w, cx| {
                if folder.live_entry(s, view).is_some_and(|(_, e)| {
                    e.kind == iris_api::SourceEntryKind::Folder && e.is_playable()
                }) {
                    s.show_sidebar_menu(Menu::Entry(stable_ui_hash((folder.id, view))), w, cx);
                }
            }),
        )
    } else {
        row.on_mouse_down(MouseButton::Right, target.clone().menu(model))
    };
    row.when_some(description, |d, desc| d.tooltip(tip(desc, None)))
        .on_click(target.open(model))
        .into_any_element()
}

pub(super) fn render_dir_row(
    model: &Entity<WindowShell>,
    ix: usize,
    row: DirRow<'_>,
    ctx: &DirRowCtx,
    missing_thumbs: &mut Vec<MediaUri>,
    missing_local_video_thumbs: &mut Vec<PathBuf>,
    cx: &App,
) -> AnyElement {
    let kb_focused = ctx.focused_ix == Some(ix);
    match row {
        DirRow::Up(_) => unreachable!("parent is outside the Files list"),
        DirRow::LoadMore(page) => {
            let expected = page.clone();
            let generation = ctx.generation;
            let t = ctx.t;
            let (loading, error) = model
                .read(cx)
                .catalog()
                .visible_plugin_source()
                .map_or((false, None), |ps| (ps.loading, ps.error.as_ref()));
            let has_error = error.is_some();
            let loading = loading || model.read(cx).automatic_page().is_some();
            let label = if loading {
                ctx.loc.pick("正在加载更多…", "Loading more…")
            } else if has_error {
                ctx.loc
                    .pick("加载失败，点击重试", "Load failed — click to retry")
            } else {
                ctx.loc
                    .pick("本页没有新内容，继续加载", "No new items. Continue loading")
            };
            let text_col = if has_error {
                t.danger
            } else if loading || kb_focused {
                t.text
            } else {
                t.text_dim
            };
            let hover_text_col = if has_error { t.danger } else { t.text };
            let row = Button::surface(
                stable_element_id("dir-more", (generation, page)),
                (!kb_focused).then(|| {
                    gpui::StyleRefinement::default()
                        .bg(t.hover)
                        .text_color(hover_text_col)
                }),
                Some(gpui::StyleRefinement::default().bg(t.selected)),
                t,
            )
            .relative()
            .h(px(ctx.row_h))
            .w_full()
            .px(px(LOAD_MORE_PAD_X))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(LOAD_MORE_GAP))
            .rounded(t.radius_sm)
            .text_color(text_col)
            .busy_with_tip(loading, label)
            .when_some(error, |d, err| d.tooltip(tip(&err.message, None)))
            .child(icon(
                Icon::Refresh,
                IconSize::Sm,
                if loading { t.accent } else { t.text_dim },
                t,
            ))
            .child(ellipsis_text(label).text_size(t.text_sm));
            with_kb_focus_ring(row, kb_focused, t).on_click(model_listener(
                model,
                move |this, _, _, cx| {
                    if this.catalog().dir_generation() == generation {
                        this.load_catalog_page(&expected, cx);
                    }
                },
            ))
        }
        DirRow::Item(item) => item_row(
            model,
            ix,
            item,
            ctx,
            missing_thumbs,
            missing_local_video_thumbs,
            cx,
        ),
    }
}
