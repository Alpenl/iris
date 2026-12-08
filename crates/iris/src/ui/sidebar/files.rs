//! Unified `Files` sidebar view: 3-variant [`iris_app::DirRow`] (`Up`, `Item(CatalogItem)`, `LoadMore`)
//! driving local directories, `MediaSource` plugins, and favorites without render mutations.

use std::ops::Range;

use gpui::{
    AnyElement, App, Context, Div, Entity, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled,
    Window, div, prelude::FluentBuilder, px, svg, uniform_list,
};
use iris_api::v2::source::EntryActionSpec;
use iris_app::{ActiveSource, DirRow, PluginSourceView, UiLocale};
use iris_core::catalog::{CatalogItem, CatalogItemKind, MediaFilter};
use iris_core::library::{self, Kind};
use iris_core::media_uri::MediaUri;
use iris_core::player::format_time;

use super::super::actions::{OpenFile, OpenFolder};
use super::super::context_menu::{ContextMenu, ContextTarget};
use super::super::kit::list_row::{
    MediaRowSpec, folder_row, interactive_scrollbar, media_row, row_action_icon, with_kb_focus_ring,
};
use super::super::kit::{
    ButtonSize, ButtonVariant, badge_pill, bordered_button, button, hstack, icon, section_label,
    tip, vstack,
};
use super::super::nav::ListCursor;
use super::super::plugin_runtime::sources::render_source_filters;
use super::super::state::{AutoLoadMoreKey, ScrollbarTarget};
use super::super::views::model_listener;
use super::super::{IrisWindow, WindowShell};
use crate::assets::{Icon, custom_icon_path, icon_path};
use crate::theme::{ThemeFonts, ThemeTokens};

struct DirRowCtx<'a> {
    cur_uri: Option<&'a MediaUri>,
    focused_ix: Option<usize>,
    plugin_loading: bool,
    plugin_has_error: bool,
    loc: UiLocale,
    t: ThemeTokens,
}

fn item_meta_with_description(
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
fn item_meta(item: &CatalogItem) -> Option<SharedString> {
    item_meta_with_description(item, None)
}

fn entry_action_buttons(
    model: &Entity<WindowShell>,
    id_prefix: &'static str,
    ix: usize,
    uri: &MediaUri,
    folder_id: Option<String>,
    actions: &[EntryActionSpec],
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
    actions
        .iter()
        .take(3)
        .enumerate()
        .map(|(a_ix, action)| {
            let pid = plugin_id.clone();
            let sid = source_id.clone();
            let eid = entry_id.clone();
            let fid = folder_id.clone();
            let aid = action.id.clone();
            let svg_path = action
                .icon
                .as_deref()
                .and_then(custom_icon_path)
                .unwrap_or_else(|| icon_path(Icon::Command));
            div()
                .id((id_prefix, ix.saturating_mul(8).saturating_add(a_ix)))
                .size(px(20.))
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
                .child(svg().path(svg_path).size(px(12.)).text_color(t.text_dim))
                .into_any_element()
        })
        .collect()
}

/// Banner over a plugin source listing: name, back-to-local, filters, load/error/auth state.
fn source_banner(
    model: &Entity<WindowShell>,
    ps: &PluginSourceView,
    has_source_filters: bool,
    has_rows: bool,
    hide_dividers: bool,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    let loc = model.read(cx).ui_locale();
    let pid = ps.plugin_id.clone();
    let auth_cmd = ps.auth_command_id.clone();
    let badge = format!("{} · {}", ps.plugin_name, ps.source_name);
    let auth_hint = ps.auth_hint.clone();
    let title_row = div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .items_center()
                .gap(px(6.))
                .child(icon(Icon::Globe, 12., t.accent))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .line_clamp(1)
                        .text_ellipsis()
                        .text_size(t.text_sm)
                        .text_color(t.text)
                        .child(badge),
                ),
        )
        .child(
            div()
                .id("back-to-local")
                .flex_none()
                .whitespace_nowrap()
                .px(px(6.))
                .py(px(2.))
                .rounded(t.radius_sm)
                .cursor_pointer()
                .text_size(t.text_xs)
                .text_color(t.text_dim)
                .hover(|s| s.bg(t.hover).text_color(t.text))
                .child(loc.pick("返回本地", "Local"))
                .on_click(model_listener(model, |this, _, _, cx| {
                    this.browse_local_source(cx);
                })),
        );
    let auth_row = div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(
                    auth_hint
                        .unwrap_or_else(|| loc.pick("需要登录授权", "Sign in required").into()),
                ),
        )
        .when_some(auth_cmd, |r, cmd| {
            r.child(
                bordered_button("src-auth-btn", loc.pick("去认证", "Sign In"), true, t).on_click(
                    model_listener(model, move |this, _, w, cx| {
                        this.invoke_plugin_command(&pid, &cmd, w, cx);
                    }),
                ),
            )
        });
    let visible_crumbs: Vec<(usize, Option<String>, String)> = ps
        .breadcrumbs
        .iter()
        .enumerate()
        .filter_map(|(ix, crumb)| {
            let label = crumb.label.trim();
            (!label.is_empty()).then(|| (ix, crumb.folder_id.clone(), label.to_owned()))
        })
        .collect();
    let breadcrumb_row = (!visible_crumbs.is_empty()).then(|| {
        let last_pos = visible_crumbs.len() - 1;
        let pid_bc = ps.plugin_id.clone();
        let sid_bc = ps.source_id.clone();
        let mut row = div().w_full().flex().flex_wrap().items_center().gap(px(4.));
        for (pos, (ix, folder_id, label)) in visible_crumbs.into_iter().enumerate() {
            if pos > 0 {
                row = row.child(
                    div()
                        .flex_none()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child("/"),
                );
            }
            if pos == last_pos {
                row = row.child(
                    div()
                        .max_w(px(140.))
                        .min_w(px(0.))
                        .line_clamp(1)
                        .text_ellipsis()
                        .text_size(t.text_xs)
                        .text_color(t.text)
                        .child(label),
                );
            } else {
                let pid = pid_bc.clone();
                let sid = sid_bc.clone();
                row = row.child(
                    div()
                        .id(("src-crumb", ix))
                        .max_w(px(120.))
                        .min_w(px(0.))
                        .px(px(3.))
                        .py(px(1.))
                        .rounded(t.radius_sm)
                        .cursor_pointer()
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .hover(|s| s.bg(t.hover).text_color(t.text))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(model_listener(model, move |this, _, _, cx| {
                            this.clear_search_on_navigation();
                            this.browse_plugin_source(
                                &pid,
                                &sid,
                                folder_id.clone(),
                                None,
                                None,
                                cx,
                            );
                        }))
                        .child(
                            div()
                                .min_w(px(0.))
                                .line_clamp(1)
                                .text_ellipsis()
                                .child(label),
                        ),
                );
            }
        }
        row
    });
    div()
        .w_full()
        .flex_none()
        .px(px(10.))
        .py(px(6.))
        .flex()
        .flex_col()
        .gap(px(4.))
        .bg(t.window_bg)
        .when(!hide_dividers, |d| d.border_b_1().border_color(t.line))
        .child(title_row)
        .children(breadcrumb_row)
        .when(has_source_filters, |d| {
            d.child(render_source_filters(model, cx))
        })
        .when(ps.loading && has_rows, |d| {
            d.child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(loc.pick("正在加载远程目录…", "Loading remote folder…")),
            )
        })
        .when_some(ps.error.clone(), |d, err| {
            d.child(div().text_size(t.text_sm).text_color(t.danger).child(err))
        })
        .when(!ps.authenticated, |d| d.child(auth_row))
}

fn format_tab_count(count: usize) -> Option<String> {
    match count {
        0 => None,
        1..=999 => Some(count.to_string()),
        1_000..=999_999 => Some(format!("{}k+", count / 1_000)),
        _ => Some(format!("{}m+", count / 1_000_000)),
    }
}

/// Option A smart filter visibility: hides the media filter strip when no folder is open or when
/// the current listing only contains <= 1 media category and 0 favorites (unless a non-`All`
/// filter is currently active so the user can always reset it).
fn should_show_filter_chips(
    counts: [usize; 5],
    filter: MediaFilter,
    has_source_context: bool,
) -> bool {
    if filter != MediaFilter::All {
        return true;
    }
    let [_, video, audio, photo, favorite] = counts;
    if favorite > 0 {
        return true;
    }
    if !has_source_context {
        return false;
    }
    let distinct_media_kinds =
        usize::from(video > 0) + usize::from(audio > 0) + usize::from(photo > 0);
    distinct_media_kinds >= 2
}

fn filter_chips(
    model: &Entity<WindowShell>,
    filter: MediaFilter,
    counts: [usize; 5],
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    let [all, video, audio, photo, favorite] = counts;
    let mono_font = ThemeFonts::of(cx).mono;
    let chip_h = (f32::from(t.control_h_sm) - 2.).max(20.);
    let candidates = [
        (loc.pick("全部", "All"), all, MediaFilter::All),
        (loc.pick("视频", "Video"), video, MediaFilter::Video),
        (loc.pick("音频", "Audio"), audio, MediaFilter::Audio),
        (loc.pick("图片", "Photo"), photo, MediaFilter::Photo),
        (
            loc.pick("收藏", "Fav"),
            favorite,
            MediaFilter::FavoritesOnly,
        ),
    ];
    div()
        .w_full()
        .flex_none()
        .px(px(8.))
        .pt(px(5.))
        .pb(px(3.))
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(4.))
        .children(
            candidates
                .into_iter()
                .enumerate()
                .filter(|(_, (_, cnt, f))| *f == MediaFilter::All || *cnt > 0 || *f == filter)
                .map(|(i, (lbl, cnt, f))| {
                    let active = f == filter;
                    let count_str = format_tab_count(cnt);
                    div()
                        .id(("dir-ftab", i))
                        .h(px(chip_h))
                        .px(px(8.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .rounded(px(99.))
                        .border_1()
                        .cursor_pointer()
                        .text_size(t.text_xs)
                        .when(active, |d| {
                            d.bg(t.selected).border_color(t.accent).text_color(t.text)
                        })
                        .when(!active, |d| {
                            d.bg(t.panel)
                                .border_color(t.line)
                                .text_color(t.text_dim)
                                .hover(|s| {
                                    s.bg(t.hover).border_color(t.line_strong).text_color(t.text)
                                })
                        })
                        .tooltip(tip(format!("{lbl} ({cnt})"), None))
                        .on_click(model_listener(model, move |this, _, _, cx| {
                            this.catalog_ui.dir_focus_index = None;
                            this.app.set_filter(f);
                            this.reset_directory_scroll();
                            this.scan_visible_favorites(cx);
                            this.notify_ui(cx);
                        }))
                        .child(lbl)
                        .when_some(count_str, |d, compact| {
                            d.child(
                                div()
                                    .font_family(mono_font.clone())
                                    .text_color(if active { t.accent } else { t.text_faint })
                                    .child(compact),
                            )
                        })
                }),
        )
}

fn empty_list_box(
    message: &'static str,
    is_error: bool,
    cta: Option<AnyElement>,
    t: ThemeTokens,
) -> Stateful<Div> {
    div()
        .id("sidebar-empty-box")
        .size_full()
        .overflow_y_scroll()
        .px(px(14.))
        .py(px(12.))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(10.))
        .child(
            div()
                .w_full()
                .text_center()
                .text_size(t.text_md)
                .text_color(if is_error { t.danger } else { t.text_faint })
                .child(message),
        )
        .children(cta)
}

/// Right-click handler that opens the media context menu for one catalog row.
fn context_menu_listener(
    model: &Entity<WindowShell>,
    uri: MediaUri,
    title: String,
    kind: Option<Kind>,
    folder_id: Option<String>,
) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
    model_listener(model, move |this, ev: &MouseDownEvent, w, cx| {
        this.overlays.open_context_menu(ContextMenu {
            pos: ev.position,
            target: ContextTarget::Media {
                uri: uri.clone(),
                title: title.clone(),
                kind,
                folder_id: folder_id.clone(),
            },
        });
        this.reconcile_input_focus(w, cx);
        cx.stop_propagation();
        this.notify_ui(cx);
    })
}

fn folder_item_row(
    model: &Entity<WindowShell>,
    ix: usize,
    item: CatalogItem,
    kb_focused: bool,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let title = item.name.clone();
    let fid_menu = match &item.kind {
        CatalogItemKind::Folder { folder_id } => folder_id.clone(),
        CatalogItemKind::Media(_) => None,
    };
    let (playable_folder, actions, entry_badge, entry_desc, active_folder_id) = {
        let m = model.read(cx);
        let active_fid = match m.catalog().active_source() {
            ActiveSource::Plugin(ps) => ps.folder_id.clone(),
            ActiveSource::Local => None,
        };
        if let MediaUri::Plugin {
            plugin_id,
            source_id,
            entry_id,
        } = &item.uri
            && let Some(entry) = m
                .plugins()
                .source_entry_for_plugin(plugin_id, source_id, entry_id)
        {
            (
                entry.playable_folder,
                entry.actions.clone(),
                entry
                    .badge
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                entry
                    .description
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                active_fid,
            )
        } else {
            (false, Vec::new(), None, None, active_fid)
        }
    };
    let sub = item
        .subtitle
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(entry_desc.as_deref())
        .map(|s| SharedString::from(s.to_owned()));
    let badge_el = entry_badge.map(|b| badge_pill(b, false, t, cx).into_any_element());
    let play_btn = if playable_folder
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
        Some(
            row_action_icon(("dir-folder-play", ix), Icon::Play, false, true, t)
                .tooltip(tip(loc.pick("播放文件夹", "Play Folder"), None))
                .on_click(model_listener(model, move |this, _, _, cx| {
                    this.resolve_plugin_entry(&pid, &sid, &eid, Some(play_title.clone()), None, cx);
                }))
                .into_any_element(),
        )
    } else {
        None
    };
    let action_btns = entry_action_buttons(
        model,
        "dir-folder-act",
        ix,
        &item.uri,
        active_folder_id,
        &actions,
        t,
    );
    let on_menu = context_menu_listener(model, item.uri.clone(), title.clone(), None, fid_menu);
    folder_row(("dir-folder", ix), false, title, sub, kb_focused, t, cx)
        .when_some(entry_desc, |d, desc| d.tooltip(tip(desc, None)))
        .children(badge_el)
        .children(play_btn)
        .children(action_btns)
        .on_mouse_down(MouseButton::Right, on_menu)
        .on_click(model_listener(model, move |this, _, _, cx| {
            this.catalog_ui.sidebar_kb_active = false;
            this.open_catalog_item(item.clone(), cx);
        }))
        .into_any_element()
}

fn favorite_star(
    model: &Entity<WindowShell>,
    ix: usize,
    uri: MediaUri,
    is_fav: bool,
    t: ThemeTokens,
) -> AnyElement {
    let glyph = if is_fav { Icon::StarFill } else { Icon::Star };
    row_action_icon(("dir-fav", ix), glyph, is_fav, false, t)
        .on_click(model_listener(model, move |this, _, _, cx| {
            this.app.toggle_favorite(&uri);
            if !this.catalog().is_favorite_scan_in_flight() {
                this.catalog_ui.favorite_scan = None;
            }
            this.scan_visible_favorites(cx);
            this.notify_ui(cx);
        }))
        .into_any_element()
}

/// Media row; pushes the item's URI onto `missing_thumbs` when a plugin thumbnail must be fetched.
fn media_item_row(
    model: &Entity<WindowShell>,
    ix: usize,
    item: CatalogItem,
    ctx: &DirRowCtx<'_>,
    missing_thumbs: &mut Vec<MediaUri>,
    cx: &App,
) -> AnyElement {
    let m = model.read(cx);
    let thumbnail = m.cached_plugin_thumbnail(&item.uri);
    if thumbnail.is_none() && m.needs_plugin_thumbnail(&item.uri) {
        missing_thumbs.push(item.uri.clone());
    }
    let kind = item.media_kind().unwrap_or(Kind::Video);
    let store = m.catalog().store();
    let (entry_watched, entry_actions, entry_badge, entry_desc, active_folder_id) = {
        let active_fid = match m.catalog().active_source() {
            ActiveSource::Plugin(ps) => ps.folder_id.clone(),
            ActiveSource::Local => None,
        };
        if let MediaUri::Plugin {
            plugin_id,
            source_id,
            entry_id,
        } = &item.uri
            && let Some(entry) = m
                .plugins()
                .source_entry_for_plugin(plugin_id, source_id, entry_id)
        {
            (
                entry.watched_ratio,
                entry.actions.clone(),
                entry
                    .badge
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                entry
                    .description
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                active_fid,
            )
        } else {
            (None, Vec::new(), None, None, active_fid)
        }
    };
    let star_btn = favorite_star(
        model,
        ix,
        item.uri.clone(),
        store.is_favorite(&item.uri),
        ctx.t,
    );
    let badge_el = entry_badge.map(|b| badge_pill(b, false, ctx.t, cx).into_any_element());
    let action_btns = entry_action_buttons(
        model,
        "dir-media-act",
        ix,
        &item.uri,
        active_folder_id,
        &entry_actions,
        ctx.t,
    );
    let trailing = if badge_el.is_none() && action_btns.is_empty() {
        star_btn
    } else {
        hstack(4.)
            .flex_none()
            .children(badge_el)
            .children(action_btns)
            .child(star_btn)
            .into_any_element()
    };
    let spec = MediaRowSpec {
        thumbnail,
        kind,
        title: item.name.clone().into(),
        meta: item_meta_with_description(&item, entry_desc.as_deref()),
        is_current: ctx.cur_uri == Some(&item.uri),
        kb_focused: ctx.focused_ix == Some(ix),
        is_live: item.is_live,
        progress: store.progress_ratio(&item.uri).or(entry_watched),
        trailing: Some(trailing),
    };
    let on_menu =
        context_menu_listener(model, item.uri.clone(), item.name.clone(), Some(kind), None);
    media_row(("dir-media", ix), spec, ctx.t, cx)
        .when_some(entry_desc, |d, desc| d.tooltip(tip(desc, None)))
        .on_mouse_down(MouseButton::Right, on_menu)
        .on_click(model_listener(model, move |this, _, _, cx| {
            this.catalog_ui.sidebar_kb_active = false;
            this.open_catalog_item(item.clone(), cx);
        }))
        .into_any_element()
}

fn render_dir_row(
    model: &Entity<WindowShell>,
    ix: usize,
    row: DirRow,
    ctx: &DirRowCtx<'_>,
    missing_thumbs: &mut Vec<MediaUri>,
    cx: &App,
) -> AnyElement {
    let kb_focused = ctx.focused_ix == Some(ix);
    match row {
        DirRow::Up {
            parent_local,
            parent_plugin,
        } => folder_row(
            ("dir-up", ix),
            true,
            ctx.loc.pick(".. 返回上级", ".. Parent Folder"),
            None,
            kb_focused,
            ctx.t,
            cx,
        )
        .on_click(model_listener(model, move |this, _, _, cx| {
            if let Some(p) = &parent_local {
                this.clear_search_on_navigation();
                this.open_path(p, cx);
            } else if let Some((pid, sid, fid)) = &parent_plugin {
                this.browse_plugin_source(pid, sid, fid.clone(), None, None, cx);
            }
        }))
        .into_any_element(),
        DirRow::LoadMore {
            plugin_id,
            source_id,
            folder_id,
            next_page,
        } => {
            let t = ctx.t;
            let loading = ctx.plugin_loading;
            let has_error = ctx.plugin_has_error;
            let label = if loading {
                ctx.loc.pick("正在加载更多…", "Loading more…")
            } else if has_error {
                ctx.loc
                    .pick("加载失败，点击重试", "Load failed — click to retry")
            } else {
                ctx.loc.pick("加载更多…", "Load more…")
            };
            let text_col = if has_error {
                t.danger
            } else if loading || kb_focused {
                t.text
            } else {
                t.text_dim
            };
            let hover_text_col = if has_error { t.danger } else { t.text };
            let row = div()
                .id(("dir-more", ix))
                .relative()
                .h(t.row_h)
                .w_full()
                .px(px(10.))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .rounded(t.radius_sm)
                .text_color(text_col)
                .when(loading, |d| d.cursor_default())
                .when(!loading, |d| {
                    d.cursor_pointer()
                        .when(!kb_focused, |d| {
                            d.hover(move |s| s.bg(t.hover).text_color(hover_text_col))
                        })
                        .active(|s| s.bg(t.selected))
                })
                .child(icon(
                    Icon::Refresh,
                    13.,
                    if loading { t.accent } else { t.text_dim },
                ))
                .child(
                    div()
                        .min_w(px(0.))
                        .line_clamp(1)
                        .text_ellipsis()
                        .text_size(t.text_sm)
                        .child(label),
                )
                .on_click(model_listener(model, move |this, _, _, cx| {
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
                }));
            with_kb_focus_ring(row, kb_focused, t).into_any_element()
        }
        DirRow::Item(item) if item.is_folder() => {
            folder_item_row(model, ix, item, kb_focused, ctx.loc, ctx.t, cx)
        }
        DirRow::Item(item) => media_item_row(model, ix, item, ctx, missing_thumbs, cx),
    }
}

pub(super) fn render_sidebar_files(
    model: &Entity<WindowShell>,
    scrollbar_right_inset: f32,
    window: &Window,
    cx: &mut Context<IrisWindow>,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    if super::catalog_sync::take_pending_remote_search_clear(m.catalog().dir_generation())
        && m.catalog().search_query().trim().is_empty()
        && m.active_plugin_remote_search_active()
    {
        let weak = model.downgrade();
        window.on_next_frame(move |_, cx| {
            let _ = weak.update(cx, |this, cx| {
                if this.catalog().search_query().trim().is_empty()
                    && this.active_plugin_remote_search_active()
                {
                    this.clear_directory_search(cx);
                }
            });
        });
    }
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let filter = m.catalog().filter();
    let row_count = m.catalog().rows().len();
    let counts = m.catalog().counts();
    let favorite_count = counts.favorite;
    let tab_counts = [
        counts.total_media(),
        counts.video,
        counts.audio,
        counts.photo,
        favorite_count,
    ];
    let favorites_loading = filter == MediaFilter::FavoritesOnly
        && m.catalog().favorite_items().is_empty()
        && favorite_count > 0;
    let dir_scroll = m.catalog_ui.dir_scroll.clone();
    let has_source_filters = !m.plugins().source_filters().is_empty();
    let hide_dividers = m.hide_shell_dividers();

    let has_source_context = match m.catalog().active_source() {
        ActiveSource::Local => m.catalog().local_dir().folder().is_some(),
        ActiveSource::Plugin(_) => true,
    };
    let banner = match m.catalog().active_source() {
        ActiveSource::Local => None,
        ActiveSource::Plugin(ps) => Some(source_banner(
            model,
            ps,
            has_source_filters,
            row_count > 0,
            hide_dividers,
            t,
            cx,
        )),
    };
    let filters = should_show_filter_chips(tab_counts, filter, has_source_context)
        .then(|| filter_chips(model, filter, tab_counts, loc, t, cx));

    let dragging_scroll = m
        .chrome
        .scrub
        .scrollbar_drag
        .is_some_and(|d| d.target == ScrollbarTarget::Files);
    let weak_scroll = model.downgrade();
    let scrollbar = interactive_scrollbar(
        "files-vscroll",
        &dir_scroll,
        dragging_scroll,
        scrollbar_right_inset,
        t,
        move |grab_offset, _, cx| {
            let _ = weak_scroll.update(cx, |this, cx| {
                this.begin_scrollbar_drag(ScrollbarTarget::Files, grab_offset, cx);
            });
        },
    );
    let list = uniform_list(
        "sidebar-files-list",
        row_count,
        cx.processor(|win: &mut IrisWindow, range: Range<usize>, window, cx| {
            let model = win.model.clone();
            let m = model.read(cx);
            let t = ThemeTokens::of(cx);
            let cur_uri = m.playback_view().current_media_uri();
            let total_rows = m.catalog().rows().len();
            let range_end = range.end;
            let focused_ix = if m.text_inputs.search_open || m.catalog_ui.sidebar_kb_active {
                ListCursor::clamp(m.catalog_ui.dir_focus_index, total_rows)
            } else {
                None
            };
            let (plugin_loading, plugin_has_error) = match m.catalog().active_source() {
                ActiveSource::Plugin(ps) => (ps.loading, ps.error.is_some()),
                ActiveSource::Local => (false, false),
            };
            let row_ctx = DirRowCtx {
                cur_uri: cur_uri.as_ref(),
                focused_ix,
                plugin_loading,
                plugin_has_error,
                loc: m.ui_locale(),
                t,
            };
            let mut missing_thumbs: Vec<MediaUri> = Vec::new();

            let elements: Vec<AnyElement> = range
                .map(|ix| match m.catalog().rows().get(ix).cloned() {
                    Some(row) => render_dir_row(&model, ix, row, &row_ctx, &mut missing_thumbs, cx),
                    None => div().into_any_element(),
                })
                .collect();

            if !missing_thumbs.is_empty() {
                let weak = win.model.downgrade();
                window.on_next_frame(move |_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.request_plugin_thumbnails(missing_thumbs, cx);
                    });
                });
            }

            if m.catalog().filter() == MediaFilter::All
                && m.catalog().search_query().trim().is_empty()
                && range_end >= total_rows.saturating_sub(4)
                && !m.catalog().items().is_empty()
                && let Some(DirRow::LoadMore {
                    plugin_id,
                    source_id,
                    folder_id,
                    next_page,
                }) = m.catalog().rows().last().cloned()
                && let ActiveSource::Plugin(ps) = m.catalog().active_source()
                && !ps.loading
                && ps.error.is_none()
                && ps.remote_search_query.is_none()
            {
                let key = AutoLoadMoreKey {
                    dir_generation: m.catalog().dir_generation(),
                    plugin_id: plugin_id.clone(),
                    source_id: source_id.clone(),
                    folder_id: folder_id.clone(),
                    next_page: next_page.clone(),
                };
                if m.catalog_ui.auto_load_more_key.as_ref() != Some(&key) {
                    let weak = win.model.downgrade();
                    window.on_next_frame(move |_, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.auto_load_more_plugin_source(
                                plugin_id, source_id, folder_id, next_page, cx,
                            );
                        });
                    });
                }
            }
            elements
        }),
    )
    .track_scroll(dir_scroll)
    .size_full();

    let empty_view = (row_count == 0).then(|| {
        let has_search = !m.catalog().search_query().trim().is_empty();
        let make_reset_btn = |label: &'static str| {
            bordered_button("dir-empty-reset", label, false, t)
                .on_click(model_listener(model, |this, _, _, cx| {
                    this.app.set_filter(MediaFilter::All);
                    this.text_inputs.search_input.clear();
                    this.clear_directory_search(cx);
                }))
                .into_any_element()
        };
        if favorites_loading {
            return empty_list_box(
                loc.pick("正在加载收藏…", "Loading favorites…"),
                false,
                None,
                t,
            );
        }
        if filter == MediaFilter::FavoritesOnly {
            return if has_search {
                empty_list_box(
                    loc.pick("暂无匹配的目录条目", "No matching items"),
                    false,
                    Some(make_reset_btn(loc.pick("重置筛选", "Reset Filter"))),
                    t,
                )
            } else {
                empty_list_box(
                    loc.pick("暂无收藏条目", "No favorite items"),
                    false,
                    Some(make_reset_btn(loc.pick("显示全部", "Show All"))),
                    t,
                )
            };
        }
        match m.catalog().active_source() {
            ActiveSource::Plugin(ps) => {
                if ps.loading {
                    empty_list_box(
                        loc.pick("正在加载远程目录…", "Loading remote folder…"),
                        false,
                        None,
                        t,
                    )
                } else if ps.error.is_some() {
                    let retry_pid = ps.plugin_id.clone();
                    let retry_sid = ps.source_id.clone();
                    let retry_btn =
                        bordered_button("dir-empty-retry", loc.pick("重试", "Retry"), false, t)
                            .on_click(model_listener(model, move |this, _, _, cx| {
                                this.refresh_plugin_source(&retry_pid, &retry_sid, cx);
                            }))
                            .into_any_element();
                    empty_list_box(
                        loc.pick("远程目录加载失败", "Failed to load remote folder"),
                        true,
                        Some(retry_btn),
                        t,
                    )
                } else if filter != MediaFilter::All
                    || has_search
                    || ps.remote_search_query.is_some()
                {
                    empty_list_box(
                        loc.pick("暂无匹配的目录条目", "No matching items"),
                        false,
                        Some(make_reset_btn(loc.pick("重置筛选", "Reset Filter"))),
                        t,
                    )
                } else {
                    empty_list_box(
                        loc.pick("此远程目录为空", "This remote folder is empty"),
                        false,
                        None,
                        t,
                    )
                }
            }
            ActiveSource::Local => {
                if m.catalog().local_dir().folder().is_none() {
                    let can_mixed = cx.can_select_mixed_files_and_dirs();
                    let actions_row = hstack(6.)
                        .flex_wrap()
                        .justify_center()
                        .when(!can_mixed, |d| {
                            d.child(
                                button(
                                    "dir-empty-open-folder",
                                    loc.pick("打开文件夹…", "Open Folder…"),
                                    ButtonVariant::Secondary,
                                    ButtonSize::Md,
                                    t,
                                )
                                .on_click(model_listener(
                                    model,
                                    |this, _, w, cx| {
                                        this.open_folder(&OpenFolder, w, cx);
                                    },
                                )),
                            )
                        })
                        .child(
                            button(
                                "dir-empty-open-file",
                                if can_mixed {
                                    loc.pick("打开文件 / 目录…", "Open File / Folder…")
                                } else {
                                    loc.pick("打开文件…", "Open File…")
                                },
                                ButtonVariant::Secondary,
                                ButtonSize::Md,
                                t,
                            )
                            .on_click(model_listener(
                                model,
                                |this, _, w, cx| {
                                    this.open_file(&OpenFile, w, cx);
                                },
                            )),
                        );

                    let quick_bookmarks: Vec<_> =
                        m.catalog().bookmarks().iter().take(3).cloned().collect();
                    let store = m.catalog().store();
                    let quick_recents: Vec<_> = store
                        .recent()
                        .iter()
                        .take(3)
                        .map(|u| {
                            (
                                u.clone(),
                                store.recent_title(u).map(str::to_owned),
                                store.recent_display_name(u),
                            )
                        })
                        .collect();
                    let has_quick = !quick_bookmarks.is_empty() || !quick_recents.is_empty();
                    let cta = vstack(12.)
                        .w_full()
                        .max_w(px(340.))
                        .items_center()
                        .child(actions_row)
                        .when(has_quick, |d| {
                            d.child(
                                vstack(6.)
                                    .w_full()
                                    .pt(px(6.))
                                    .border_t_1()
                                    .border_color(t.line)
                                    .when(!quick_bookmarks.is_empty(), |col| {
                                        col.child(section_label(
                                            loc.pick("常驻书签", "Bookmarks"),
                                            t,
                                        ))
                                        .children(
                                            quick_bookmarks.into_iter().enumerate().map(
                                                |(i, bm)| {
                                                    let name = bm.name.clone();
                                                    div()
                                                        .id(("dir-empty-bm", i))
                                                        .w_full()
                                                        .min_h(t.control_h_md)
                                                        .px(px(8.))
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(6.))
                                                        .rounded(t.radius_sm)
                                                        .cursor_pointer()
                                                        .hover(|s| s.bg(t.hover))
                                                        .child(icon(Icon::Bookmark, 13., t.accent))
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w(px(0.))
                                                                .line_clamp(1)
                                                                .text_ellipsis()
                                                                .text_size(t.text_sm)
                                                                .text_color(t.text)
                                                                .child(name),
                                                        )
                                                        .on_click(model_listener(
                                                            model,
                                                            move |this, _, _, cx| {
                                                                this.open_bookmark(&bm, cx);
                                                            },
                                                        ))
                                                },
                                            ),
                                        )
                                    })
                                    .when(!quick_recents.is_empty(), |col| {
                                        col.child(section_label(loc.pick("最近播放", "Recent"), t))
                                            .children(quick_recents.into_iter().enumerate().map(
                                                |(i, (uri, stored_title, label))| {
                                                    let glyph = match &uri {
                                                        MediaUri::Local(p) => {
                                                            match library::kind_of(p) {
                                                                Some(Kind::Video) => Icon::Video,
                                                                Some(Kind::Photo) => Icon::Photo,
                                                                Some(Kind::Audio) => Icon::Music,
                                                                None => Icon::Folder,
                                                            }
                                                        }
                                                        MediaUri::Plugin {
                                                            plugin_id,
                                                            source_id,
                                                            ..
                                                        } => m.plugin_source_icon(
                                                            plugin_id, source_id,
                                                        ),
                                                        MediaUri::HttpUrl(_) => Icon::Link,
                                                    };
                                                    div()
                                                        .id(("dir-empty-rec", i))
                                                        .w_full()
                                                        .min_h(t.control_h_md)
                                                        .px(px(8.))
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(6.))
                                                        .rounded(t.radius_sm)
                                                        .cursor_pointer()
                                                        .hover(|s| s.bg(t.hover))
                                                        .child(icon(glyph, 13., t.text_dim))
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w(px(0.))
                                                                .line_clamp(1)
                                                                .text_ellipsis()
                                                                .text_size(t.text_sm)
                                                                .text_color(t.text_muted)
                                                                .child(label),
                                                        )
                                                        .on_click(model_listener(
                                                            model,
                                                            move |this, _, _, cx| {
                                                                this.catalog_ui.sidebar_kb_active =
                                                                    false;
                                                                this.open_media_uri(
                                                                    &uri,
                                                                    stored_title.clone(),
                                                                    cx,
                                                                );
                                                            },
                                                        ))
                                                },
                                            ))
                                    }),
                            )
                        })
                        .into_any_element();
                    empty_list_box(
                        loc.pick("尚未打开本地文件夹", "No folder open"),
                        false,
                        Some(cta),
                        t,
                    )
                } else if filter != MediaFilter::All || has_search {
                    empty_list_box(
                        loc.pick("暂无匹配的目录条目", "No matching items"),
                        false,
                        Some(make_reset_btn(loc.pick("重置筛选", "Reset Filter"))),
                        t,
                    )
                } else {
                    empty_list_box(
                        loc.pick(
                            "当前文件夹没有可播放的媒体",
                            "No playable media in this folder",
                        ),
                        false,
                        None,
                        t,
                    )
                }
            }
        }
    });
    div()
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .children(banner)
        .children(filters)
        .child(
            div()
                .relative()
                .w_full()
                .flex_1()
                .min_h(px(0.))
                .children(empty_view)
                .when(row_count > 0, |d| d.child(list).children(scrollbar)),
        )
}

#[cfg(test)]
mod tests {
    use iris_core::catalog::{CatalogItem, CatalogItemKind, MediaFilter};
    use iris_core::library::Kind;
    use iris_core::media_uri::MediaUri;

    use super::{
        format_tab_count, item_meta, item_meta_with_description, should_show_filter_chips,
    };

    #[test]
    fn filter_chips_auto_hide_for_empty_or_single_category_and_show_for_mixed_or_active_filter() {
        // Empty folder / fresh launch: hidden unless an explicit filter is active.
        assert!(!should_show_filter_chips(
            [0, 0, 0, 0, 0],
            MediaFilter::All,
            false
        ));
        assert!(!should_show_filter_chips(
            [0, 0, 0, 0, 0],
            MediaFilter::All,
            true
        ));
        assert!(should_show_filter_chips(
            [0, 0, 0, 0, 0],
            MediaFilter::FavoritesOnly,
            false
        ));

        // Single media category with 0 favorites: hidden under All, shown if filtered.
        assert!(!should_show_filter_chips(
            [12, 12, 0, 0, 0],
            MediaFilter::All,
            true
        ));
        assert!(!should_show_filter_chips(
            [8, 0, 0, 8, 0],
            MediaFilter::All,
            true
        ));
        assert!(should_show_filter_chips(
            [12, 12, 0, 0, 0],
            MediaFilter::Video,
            true
        ));

        // Single media category + favorites, or >= 2 media categories: shown.
        assert!(should_show_filter_chips(
            [12, 12, 0, 0, 2],
            MediaFilter::All,
            true
        ));
        assert!(should_show_filter_chips(
            [7, 3, 1, 3, 0],
            MediaFilter::All,
            true
        ));
    }

    #[test]
    fn format_tab_count_omits_zero_and_compacts_large_counts() {
        assert_eq!(format_tab_count(0), None);
        assert_eq!(format_tab_count(1), Some("1".into()));
        assert_eq!(format_tab_count(999), Some("999".into()));
        assert_eq!(format_tab_count(1_000), Some("1k+".into()));
        assert_eq!(format_tab_count(12_500), Some("12k+".into()));
        assert_eq!(format_tab_count(1_000_000), Some("1m+".into()));
        assert_eq!(format_tab_count(2_500_000), Some("2m+".into()));
    }

    #[test]
    fn item_meta_formats_subtitle_and_duration_cleanly() {
        let base = |subtitle: Option<&str>, duration: Option<f64>| CatalogItem {
            uri: MediaUri::HttpUrl("https://example.com/a.mp4".into()),
            name: "Demo".into(),
            kind: CatalogItemKind::Media(Kind::Video),
            size: 0,
            modified_secs: 0,
            duration,
            subtitle: subtitle.map(str::to_owned),
            is_live: false,
            variants: Vec::new(),
        };
        assert_eq!(
            item_meta(&base(Some("1080p"), Some(125.0))),
            Some("1080p · 02:05".into())
        );
        assert_eq!(
            item_meta(&base(Some("Author"), None)),
            Some("Author".into())
        );
        assert_eq!(item_meta(&base(None, Some(3661.0))), Some("1:01:01".into()));
        assert_eq!(item_meta(&base(Some("  "), Some(0.0))), None);
        assert_eq!(
            item_meta_with_description(&base(None, Some(90.0)), Some("Season 1 Premiere")),
            Some("Season 1 Premiere · 01:30".into())
        );
        assert_eq!(
            item_meta_with_description(
                &base(Some("1080p"), Some(90.0)),
                Some("Ignored when subtitle present")
            ),
            Some("1080p · 01:30".into())
        );
        assert_eq!(
            item_meta_with_description(&base(None, None), Some("  ")),
            None
        );
    }
}
