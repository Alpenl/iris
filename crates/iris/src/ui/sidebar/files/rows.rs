//! Virtualized row renderers for the `Files` sidebar view: parent folder (`Up`),
//! subfolders, media items with thumbnails/badges/actions/favorite stars, and `LoadMore`.

use std::path::PathBuf;

use gpui::{
    AnyElement, App, ElementId, Entity, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px, svg,
};
use iris_api::v2::source::SourceEntry;
use iris_app::{ActiveSource, DirRow, UiLocale};
use iris_core::catalog::{CatalogItem, CatalogItemKind};
use iris_core::library::Kind;
use iris_core::media_uri::MediaUri;
use iris_core::player::format_time;
use iris_core::settings::SidebarRowDensity;

use crate::assets::{Icon, custom_icon_path, icon_path};
use crate::theme::{SPACE_XS, ThemeTokens};
use crate::ui::WindowShell;
use crate::ui::context_menu::ContextTarget;
use crate::ui::kit::IconSize;
use crate::ui::kit::list_row::{
    FolderCover, FolderRowSpec, MediaRowSpec, folder_row, media_row, media_row_id, row_action_icon,
    with_kb_focus_ring,
};
use crate::ui::kit::{Button, badge_pill, ellipsis_text, hstack, icon, stable_element_id, tip};
use crate::ui::views::model_listener;

const ENTRY_ACTION_BTN_SIZE: f32 = 20.;
const LOAD_MORE_PAD_X: f32 = 10.;
const LOAD_MORE_GAP: f32 = 6.;

pub(super) struct DirRowCtx {
    pub(super) current_row: Option<usize>,
    pub(super) focused_ix: Option<usize>,
    pub(super) plugin_loading: bool,
    pub(super) plugin_has_error: bool,
    pub(super) density: SidebarRowDensity,
    pub(super) row_h: f32,
    pub(super) loc: UiLocale,
    pub(super) t: ThemeTokens,
}

pub(super) fn item_meta_with_description(
    item: &CatalogItem,
    description: Option<&str>,
) -> Option<SharedString> {
    let sub = item
        .subtitle
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| description.map(str::trim).filter(|s| !s.is_empty()));
    let dur = item
        .duration
        .filter(|d| d.is_finite() && *d > 0.)
        .map(format_time);
    match (sub, dur) {
        (Some(sub), Some(dur)) => Some(format!("{sub} · {dur}").into()),
        (Some(sub), None) => Some(sub.to_owned().into()),
        (None, Some(dur)) => Some(dur.into()),
        (None, None) => None,
    }
}

#[cfg(test)]
pub(super) fn item_meta(item: &CatalogItem) -> Option<SharedString> {
    item_meta_with_description(item, None)
}

fn source_entry<'a>(m: &'a WindowShell, uri: &MediaUri) -> Option<&'a SourceEntry> {
    let MediaUri::Plugin {
        plugin_id,
        source_id,
        entry_id,
    } = uri
    else {
        return None;
    };
    m.plugins()
        .source_entry_for_plugin(plugin_id, source_id, entry_id)
}

/// Stable identity for an action nested inside a virtualized directory row.
/// GPUI keeps pointer state by `ElementId`, so an index-based action id can
/// route a delayed click to a different item after sorting or filtering.
pub(super) fn directory_action_id(
    prefix: &'static str,
    uri: &MediaUri,
    action_id: &str,
) -> ElementId {
    stable_element_id(prefix, (uri, action_id))
}

pub(super) fn directory_row_present(rows: &[DirRow], uri: &MediaUri) -> bool {
    rows.iter()
        .any(|row| matches!(row, DirRow::Item(item) if item.row_uri() == uri))
}

fn parent_row_id(
    parent_local: Option<&PathBuf>,
    parent_plugin: Option<&(String, String, Option<String>)>,
) -> ElementId {
    if let Some(path) = parent_local {
        return media_row_id("dir-up", &MediaUri::Local(path.clone()));
    }
    if let Some((plugin_id, source_id, folder_id)) = parent_plugin {
        return media_row_id(
            "dir-up",
            &MediaUri::Plugin {
                plugin_id: plugin_id.clone(),
                source_id: source_id.clone(),
                entry_id: folder_id.clone().unwrap_or_default(),
            },
        );
    }
    // `DirRow::Up` always carries one parent, but keep the fallback stable if
    // a future source introduces an empty parent row.
    "dir-up-empty".into()
}

fn load_more_row_id(
    plugin_id: &str,
    source_id: &str,
    folder_id: Option<&str>,
    next_page: &str,
) -> ElementId {
    stable_element_id("dir-more", (plugin_id, source_id, folder_id, next_page))
}

fn entry_text(text: Option<&str>) -> Option<String> {
    text.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

// This explicit action ID tells Iris that the source owns its own server-side
// favorite state. Do not also render Iris' local-library favorite star.
const PIPIGX_FAVORITE_ACTION_ID: &str = "pipigx_favorite_toggle";

fn entry_action_buttons(
    model: &Entity<WindowShell>,
    id_prefix: &'static str,
    uri: &MediaUri,
    m: &WindowShell,
    entry: Option<&SourceEntry>,
    t: ThemeTokens,
) -> Vec<AnyElement> {
    let MediaUri::Plugin {
        plugin_id,
        source_id,
        entry_id,
    } = uri
    else {
        return Vec::new();
    };
    let Some(entry) = entry else {
        return Vec::new();
    };
    let folder_id = match m.catalog().active_source() {
        ActiveSource::Plugin(ps) => ps.folder_id.as_ref(),
        ActiveSource::Local | ActiveSource::Archive => None,
    };
    entry
        .actions
        .iter()
        .take(4)
        .map(|action| {
            let pid = plugin_id.clone();
            let sid = source_id.clone();
            let eid = entry_id.clone();
            let fid = folder_id.cloned();
            let aid = action.id.clone();
            let row_uri = uri.clone();
            let comment_button = action.icon.as_deref() == Some("message-circle");
            let pipigx_favorite_button = action.id == PIPIGX_FAVORITE_ACTION_ID;
            let is_pipigx_favorited = pipigx_favorite_button && action.label == "已收藏";
            let svg_path = if comment_button {
                icon_path(Icon::MessageCircle)
            } else if pipigx_favorite_button {
                icon_path(if is_pipigx_favorited {
                    Icon::StarFill
                } else {
                    Icon::Star
                })
            } else {
                action
                    .icon
                    .as_deref()
                    .and_then(custom_icon_path)
                    .unwrap_or_else(|| icon_path(Icon::Command))
            };
            div()
                .id(directory_action_id(id_prefix, uri, &action.id))
                .size(px(ENTRY_ACTION_BTN_SIZE))
                .when(comment_button || pipigx_favorite_button, |d| {
                    d.w(px(if pipigx_favorite_button { 64. } else { 32. }))
                        .px(px(4.))
                        .gap(px(3.))
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                })
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(t.radius_sm)
                .cursor_pointer()
                .hover(|s| s.bg(t.panel))
                .tooltip(tip(action.label.clone(), None))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(model_listener(model, move |this, _, w, cx| {
                    if !directory_row_present(this.catalog().rows(), &row_uri) {
                        return;
                    }
                    this.invoke_plugin_source_entry_action(
                        &pid,
                        &sid,
                        fid.clone(),
                        &eid,
                        &aid,
                        w,
                        cx,
                    );
                }))
                .when(!comment_button, |d| {
                    d.child(svg().path(svg_path).size(t.icon_sm).text_color(t.text_dim))
                })
                .when(comment_button, |d| d.child("_O"))
                .when(pipigx_favorite_button, |d| {
                    d.child(if is_pipigx_favorited { "已收藏" } else { "收藏" })
                })
                .into_any_element()
        })
        .collect()
}

/// Right-click handler that opens the media context menu for one catalog row.
fn context_menu_listener(
    model: &Entity<WindowShell>,
    uri: MediaUri,
    catalog_row: Option<Box<MediaUri>>,
    title: String,
    kind: Option<Kind>,
    folder_id: Option<String>,
) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
    model_listener(model, move |this, ev: &MouseDownEvent, w, cx| {
        this.open_context_menu_at(
            ev.position,
            ContextTarget::Media {
                uri: uri.clone(),
                catalog_row: catalog_row.clone(),
                title: title.clone(),
                kind,
                folder_id: folder_id.clone(),
            },
            w,
            cx,
        );
    })
}

/// Folder row; pushes the item's URI onto `missing_thumbs` when its plugin cover must be fetched.
fn folder_item_row(
    model: &Entity<WindowShell>,
    ix: usize,
    item: CatalogItem,
    ctx: &DirRowCtx,
    missing_thumbs: &mut Vec<MediaUri>,
    cx: &App,
) -> AnyElement {
    let t = ctx.t;
    let loc = ctx.loc;
    let density = ctx.density;
    let title = item.name.clone();
    let fid_menu = match &item.kind {
        CatalogItemKind::Folder { folder_id } => folder_id.clone(),
        CatalogItemKind::Media(_) => None,
    };
    let m = model.read(cx);
    let entry = source_entry(m, item.row_uri());
    let cover = if entry.is_some_and(|e| e.thumbnail.is_some()) {
        match m.cached_plugin_thumbnail(item.row_uri()) {
            Some(image) => FolderCover::Ready(image),
            None => {
                if m.needs_plugin_thumbnail(item.row_uri()) {
                    missing_thumbs.push(item.row_uri().clone());
                }
                FolderCover::Loading
            }
        }
    } else {
        FolderCover::None
    };
    let entry_desc = entry.and_then(|e| entry_text(e.description.as_deref()));
    let archive_badge = match &item.uri {
        MediaUri::Local(path) if iris_core::archive::is_archive(path) => {
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("cbz"))
            {
                Some("CBZ".to_owned())
            } else {
                Some("ZIP".to_owned())
            }
        }
        _ => None,
    };
    let entry_badge = entry
        .and_then(|e| entry_text(e.badge.as_deref()))
        .or(archive_badge);
    let sub = item
        .subtitle
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(entry_desc.as_deref())
        .map(|s| SharedString::from(s.to_owned()));
    let badge_el = entry_badge.map(|b| badge_pill(b, false, t, cx).into_any_element());
    let play_btn = if entry.is_some_and(|e| e.playable_folder)
        && let MediaUri::Plugin {
            plugin_id,
            source_id,
            entry_id,
        } = &item.uri
    {
        let pid = plugin_id.clone();
        let sid = source_id.clone();
        let eid = entry_id.clone();
        let play_title = title.clone();
        let play_uri = item.uri.clone();
        Some(
            row_action_icon(
                directory_action_id("dir-folder-play", &item.uri, "play"),
                Icon::Play,
                false,
                true,
                t,
            )
            .tooltip(tip(loc.pick("播放文件夹", "Play Folder"), None))
            .on_click(model_listener(model, move |this, _, _, cx| {
                if !directory_row_present(this.catalog().rows(), &play_uri) {
                    return;
                }
                this.open_plugin_item(
                    iris_app::ResolveEntryParams {
                        plugin_id: &pid,
                        source_id: &sid,
                        entry_id: &eid,
                        title: Some(play_title.clone()),
                        variant: None,
                    },
                    None,
                    None,
                    cx,
                );
                this.dismiss_floating_sidebar_if_open(cx);
            }))
            .into_any_element(),
        )
    } else {
        None
    };
    let actions = play_btn
        .into_iter()
        .chain(entry_action_buttons(
            model,
            "dir-folder-act",
            item.row_uri(),
            m,
            entry,
            t,
        ))
        .collect();
    let on_menu =
        context_menu_listener(model, item.uri.clone(), None, title.clone(), None, fid_menu);
    let row_uri = item.uri.clone();
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let cover_id = match &cover {
        FolderCover::Ready(image) => Some(image.id.0),
        FolderCover::None | FolderCover::Loading => None,
    };
    let spec = FolderRowSpec {
        is_up: false,
        title: title.into(),
        subtitle: sub,
        cover,
        badge: badge_el,
        actions,
        kb_focused: ctx.focused_ix == Some(ix),
        density,
    };
    let row = folder_row(media_row_id("dir-folder", &item.uri), spec, t, cx);
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let row = with_cover_probe(row, m, ix, cover_id);
    row.when_some(entry_desc, |d, desc| d.tooltip(tip(desc, None)))
        .when(density.is_comfortable(), |d| {
            d.child(
                div()
                    .flex_none()
                    .text_size(t.text_sm)
                    .text_color(t.text_faint)
                    .child("›"),
            )
        })
        .on_mouse_down(MouseButton::Right, on_menu)
        .on_click(model_listener(model, move |this, _, _, cx| {
            if !directory_row_present(this.catalog().rows(), &row_uri) {
                return;
            }
            this.catalog_ui.sidebar_kb_active = false;
            this.catalog_ui.dir_focus_index = None;
            this.open_catalog_item(item.clone(), cx);
        }))
        .into_any_element()
}

fn favorite_star(
    model: &Entity<WindowShell>,
    item: &CatalogItem,
    is_fav: bool,
    t: ThemeTokens,
) -> AnyElement {
    let row = item.row_uri().clone();
    let uri = item.uri.clone();
    let glyph = if is_fav { Icon::StarFill } else { Icon::Star };
    row_action_icon(
        directory_action_id("dir-fav", &row, "favorite"),
        glyph,
        is_fav,
        false,
        t,
    )
    .on_click(model_listener(model, move |this, _, _, cx| {
        if !this
            .catalog()
            .items()
            .iter()
            .any(|item| item.row_uri() == &row && item.uri == uri)
        {
            return;
        }
        this.app.toggle_favorite(&uri);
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

/// Media row; pushes the item's URI onto `missing_thumbs` when a plugin thumbnail must be fetched,
/// or onto `missing_local_video_thumbs` when a local video thumbnail should be extracted.
fn media_item_row(
    model: &Entity<WindowShell>,
    ix: usize,
    item: CatalogItem,
    ctx: &DirRowCtx,
    missing_thumbs: &mut Vec<MediaUri>,
    missing_local_video_thumbs: &mut Vec<PathBuf>,
    cx: &App,
) -> AnyElement {
    let m = model.read(cx);
    let kind = item.media_kind().unwrap_or(Kind::Video);
    let thumbnail = match &item.uri {
        MediaUri::Local(path) if kind == Kind::Video => {
            if iris_core::library::is_slow_network_path(path) {
                None
            } else {
                let thumb = m.cached_local_video_thumbnail(path);
                if thumb.is_none() && m.needs_local_video_thumbnail(path) {
                    missing_local_video_thumbs.push(path.clone());
                }
                thumb
            }
        }
        _ => {
            let thumb = m.cached_plugin_thumbnail(item.row_uri());
            if thumb.is_none() && m.needs_plugin_thumbnail(item.row_uri()) {
                missing_thumbs.push(item.row_uri().clone());
            }
            thumb
        }
    };
    let store = m.catalog().store();
    let entry = source_entry(m, item.row_uri());
    let entry_desc = entry.and_then(|e| entry_text(e.description.as_deref()));
    let entry_badge = entry.and_then(|e| entry_text(e.badge.as_deref()));
    let plugin_owns_favorite = entry.is_some_and(|entry| {
        entry
            .actions
            .iter()
            .any(|action| action.id == PIPIGX_FAVORITE_ACTION_ID)
    });
    let star_btn = (!plugin_owns_favorite)
        .then(|| favorite_star(model, &item, store.is_favorite(&item.uri), ctx.t));
    let badge_el = entry_badge.map(|b| badge_pill(b, false, ctx.t, cx).into_any_element());
    let action_btns = entry_action_buttons(model, "dir-media-act", item.row_uri(), m, entry, ctx.t);
    let trailing = if badge_el.is_none() && action_btns.is_empty() {
        star_btn
    } else {
        Some(
            hstack(SPACE_XS)
                .flex_none()
                .children(badge_el)
                .children(action_btns)
                .children(star_btn)
                .into_any_element(),
        )
    };
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let cover = thumbnail.as_ref().map(|image| image.id.0);
    let spec = MediaRowSpec {
        thumbnail,
        kind,
        title: item.name.clone().into(),
        meta: item_meta_with_description(&item, entry_desc.as_deref()),
        is_current: ctx.current_row == Some(ix),
        kb_focused: ctx.focused_ix == Some(ix),
        is_live: item.is_live,
        progress: store
            .progress_ratio(&item.uri)
            .or_else(|| entry.and_then(|e| e.watched_ratio)),
        trailing,
        density: ctx.density,
    };
    let on_menu = context_menu_listener(
        model,
        item.uri.clone(),
        Some(Box::new(item.row_uri().clone())),
        item.name.clone(),
        Some(kind),
        None,
    );
    let row = media_row(media_row_id("dir-media", item.row_uri()), spec, ctx.t, cx);
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let row = with_cover_probe(row, m, ix, cover);
    row.when_some(
        iris_core::catalog::QueueItem::from_catalog_item(&item),
        |row, q| super::super::queue::draggable(row, q, item.row_uri(), m),
    )
    .when_some(entry_desc, |d, desc| d.tooltip(tip(desc, None)))
    .on_mouse_down(MouseButton::Right, on_menu)
    .on_click(model_listener(model, move |this, _, _, cx| {
        if !this
            .catalog()
            .items()
            .iter()
            .any(|current| current.row_uri() == item.row_uri() && current.uri == item.uri)
        {
            return;
        }
        this.catalog_ui.sidebar_kb_active = false;
        this.open_catalog_item(item.clone(), cx);
        this.dismiss_floating_sidebar_if_open(cx);
    }))
    .into_any_element()
}

pub(super) fn render_dir_row(
    model: &Entity<WindowShell>,
    ix: usize,
    row: DirRow,
    ctx: &DirRowCtx,
    missing_thumbs: &mut Vec<MediaUri>,
    missing_local_video_thumbs: &mut Vec<PathBuf>,
    cx: &App,
) -> AnyElement {
    let kb_focused = ctx.focused_ix == Some(ix);
    match row {
        DirRow::Up {
            parent_local,
            parent_plugin,
        } => {
            let expected = DirRow::Up {
                parent_local: parent_local.clone(),
                parent_plugin: parent_plugin.clone(),
            };
            let row_id = parent_row_id(parent_local.as_ref(), parent_plugin.as_ref());
            folder_row(
                row_id,
                FolderRowSpec {
                    is_up: true,
                    title: ctx.loc.pick(".. 返回上级", ".. Parent Folder").into(),
                    subtitle: None,
                    cover: FolderCover::None,
                    badge: None,
                    actions: Vec::new(),
                    kb_focused,
                    density: ctx.density,
                },
                ctx.t,
                cx,
            )
            .on_click(model_listener(model, move |this, _, _, cx| {
                if this.catalog().rows().first() != Some(&expected) {
                    return;
                }
                this.catalog_ui.sidebar_kb_active = false;
                this.catalog_ui.dir_focus_index = None;
                if let Some(p) = &parent_local {
                    this.clear_search_on_navigation();
                    this.open_path(p, cx);
                } else if let Some((pid, sid, fid)) = &parent_plugin {
                    this.browse_plugin_source(pid, sid, fid.clone(), None, None, cx);
                }
            }))
            .into_any_element()
        }
        DirRow::LoadMore {
            plugin_id,
            source_id,
            folder_id,
            next_page,
        } => {
            let expected = DirRow::LoadMore {
                plugin_id: plugin_id.clone(),
                source_id: source_id.clone(),
                folder_id: folder_id.clone(),
                next_page: next_page.clone(),
            };
            let t = ctx.t;
            let loading = ctx.plugin_loading;
            let has_error = ctx.plugin_has_error;
            let label = if loading {
                ctx.loc.pick("正在加载更多…", "Loading more…")
            } else if has_error {
                ctx.loc
                    .pick("加载失败，点击重试", "Load failed — click to retry")
            } else {
                ctx.loc.pick("加载更多", "Load more")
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
                load_more_row_id(&plugin_id, &source_id, folder_id.as_deref(), &next_page),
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
                    if this.catalog().rows().last() != Some(&expected) {
                        return;
                    }
                    if matches!(
                        this.catalog().active_source(),
                        ActiveSource::Plugin(ps) if ps.loading
                    ) {
                        return;
                    }
                    this.catalog_ui.auto_load_more_key = None;
                    this.browse_plugin_source(
                        &plugin_id,
                        &source_id,
                        folder_id.clone(),
                        Some(next_page.clone()),
                        None,
                        cx,
                    );
                },
            ))
        }
        DirRow::Item(item) if item.is_folder() => {
            folder_item_row(model, ix, item, ctx, missing_thumbs, cx)
        }
        DirRow::Item(item) => media_item_row(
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
