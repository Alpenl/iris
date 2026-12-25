//! Unified `Files` sidebar view: 3-variant [`iris_app::DirRow`] (`Up`, `Item(CatalogItem)`, `LoadMore`)
//! driving local directories, `MediaSource` plugins, and favorites without render mutations.

mod banner;
mod rows;

use std::ops::Range;
use std::path::PathBuf;

use gpui::{
    AnyElement, App, Div, Entity, InteractiveElement, IntoElement, ParentElement, Stateful,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px, uniform_list,
};
use iris_app::{ActiveSource, BrowseRecentItem, DirRow, UiLocale};
use iris_core::bookmarks::PinnedBookmark;
use iris_core::catalog::MediaFilter;
use iris_core::library::{self, Kind};
use iris_core::media_uri::MediaUri;
use iris_core::settings::SidebarRowDensity;

use self::banner::{SourceBannerSpec, login_card, source_banner, source_error_recovery_card};
use self::rows::{DirRowCtx, render_dir_row};
use crate::assets::Icon;
use crate::theme::{SPACE_MD, SPACE_SM, SPACE_XS, ThemeFonts, ThemeTokens};
use crate::ui::WindowShell;
use crate::ui::actions::{OpenFile, OpenFolder};
use crate::ui::kit::IconSize;
use crate::ui::kit::list_row::{interactive_scrollbar, sidebar_row_height};
use crate::ui::kit::{
    Button, ButtonSize, ButtonVariant, bordered_button, ellipsis_text, hbetween, hstack, icon,
    section_label, tip, vstack,
};
use crate::ui::nav::ListCursor;
use crate::ui::state::{AutoLoadMoreKey, PendingVideoThumbnails, ScrollbarTarget};
use crate::ui::views::model_listener;

const FILTER_STRIP_PT: f32 = 5.;
const FILTER_STRIP_PB: f32 = 3.;
const FILTER_CHIP_RADIUS: f32 = 99.;
const EMPTY_BOX_PAD_X: f32 = 14.;
const EMPTY_BOX_GAP: f32 = 10.;
const QUICK_CTA_MAX_W: f32 = 340.;
const QUICK_SECTION_GAP: f32 = 6.;
const LAST_SEEN_PAD: f32 = 10.;

/// Adapts large 2× cover cards to compact 1× rows when the sidebar is narrow (`< 272px`).
pub(super) fn effective_sidebar_row_density(
    density: SidebarRowDensity,
    sidebar_w: f32,
) -> SidebarRowDensity {
    if iris_app::sidebar_is_narrow_at(sidebar_w) {
        SidebarRowDensity::Compact
    } else {
        density
    }
}

/// Whether multi-source plugin tabs collapse into a compact dropdown selector (`sidebar_w < 272px`).
pub(super) fn should_collapse_source_tabs(source_count: usize, sidebar_w: f32) -> bool {
    source_count > 1 && iris_app::sidebar_is_narrow_at(sidebar_w)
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
        .px(px(SPACE_SM))
        .pt(px(FILTER_STRIP_PT))
        .pb(px(FILTER_STRIP_PB))
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(SPACE_XS))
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
                        .px(px(SPACE_SM))
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(SPACE_XS))
                        .rounded(px(FILTER_CHIP_RADIUS))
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
                            this.ensure_filmstrip_thumbnails(cx);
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
        .flex()
        .flex_col()
        .child(
            div()
                .w_full()
                .flex_none()
                .my_auto()
                .px(px(EMPTY_BOX_PAD_X))
                .py(px(SPACE_MD))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(EMPTY_BOX_GAP))
                .child(
                    div()
                        .w_full()
                        .text_center()
                        .text_size(t.text_md)
                        .text_color(if is_error { t.danger } else { t.text_faint })
                        .child(message),
                )
                .children(cta),
        )
}

fn render_empty_bookmark_row(
    model: &Entity<WindowShell>,
    index: usize,
    bm: PinnedBookmark,
    t: ThemeTokens,
) -> Stateful<Div> {
    let name = bm.name.clone();
    div()
        .id(("dir-empty-bm", index))
        .w_full()
        .min_h(t.control_h_md)
        .px(px(SPACE_SM))
        .flex()
        .items_center()
        .gap(px(QUICK_SECTION_GAP))
        .rounded(t.radius_sm)
        .cursor_pointer()
        .hover(|s| s.bg(t.hover))
        .child(icon(Icon::Bookmark, IconSize::Sm, t.accent, t))
        .child(
            ellipsis_text(name)
                .flex_1()
                .text_size(t.text_sm)
                .text_color(t.text),
        )
        .on_click(model_listener(model, move |this, _, _, cx| {
            this.open_bookmark(&bm, cx);
        }))
}

fn render_empty_recent_row(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    index: usize,
    item: BrowseRecentItem,
    t: ThemeTokens,
) -> Stateful<Div> {
    let uri = item.uri;
    let stored_title = item.title;
    let label = item.display_name;
    let glyph = match &uri {
        MediaUri::Local(p) => match library::kind_of(p) {
            Some(Kind::Video) => Icon::Video,
            Some(Kind::Photo) => Icon::Photo,
            Some(Kind::Audio) => Icon::Music,
            None => Icon::Folder,
        },
        MediaUri::Archive { entry, .. } => match library::kind_of(std::path::Path::new(entry)) {
            Some(Kind::Video) => Icon::Video,
            Some(Kind::Photo) => Icon::Photo,
            Some(Kind::Audio) => Icon::Music,
            None => Icon::Folder,
        },
        MediaUri::Plugin {
            plugin_id,
            source_id,
            ..
        } => m.plugin_source_icon(plugin_id, source_id),
        MediaUri::HttpUrl(_) => Icon::Link,
    };
    div()
        .id(("dir-empty-rec", index))
        .w_full()
        .min_h(t.control_h_md)
        .px(px(SPACE_SM))
        .flex()
        .items_center()
        .gap(px(QUICK_SECTION_GAP))
        .rounded(t.radius_sm)
        .cursor_pointer()
        .hover(|s| s.bg(t.hover))
        .child(icon(glyph, IconSize::Sm, t.text_dim, t))
        .child(
            ellipsis_text(label)
                .flex_1()
                .text_size(t.text_sm)
                .text_color(t.text_muted),
        )
        .on_click(model_listener(model, move |this, _, _, cx| {
            this.catalog_ui.sidebar_kb_active = false;
            this.open_media_uri(&uri, stored_title.clone(), cx);
            this.dismiss_floating_sidebar_if_open(cx);
        }))
}

fn render_empty_local_cta(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let can_mixed = cx.can_select_mixed_files_and_dirs();
    let actions_row = hstack(QUICK_SECTION_GAP)
        .flex_wrap()
        .justify_center()
        .when(!can_mixed, |d| {
            d.child(
                Button::text(
                    "dir-empty-open-folder",
                    loc.pick("打开文件夹", "Open Folder"),
                    ButtonVariant::Secondary,
                    ButtonSize::Md,
                    t,
                )
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.open_folder(&OpenFolder, w, cx);
                })),
            )
        })
        .child(
            Button::text(
                "dir-empty-open-file",
                if can_mixed {
                    loc.pick("打开文件 / 目录", "Open File / Folder")
                } else {
                    loc.pick("打开文件", "Open File")
                },
                ButtonVariant::Secondary,
                ButtonSize::Md,
                t,
            )
            .on_click(model_listener(model, |this, _, w, cx| {
                this.open_file(&OpenFile, w, cx);
            })),
        );

    let quick_bookmarks: Vec<_> = m.catalog().bookmarks().iter().take(3).cloned().collect();
    let quick_recents = m.app.browse_home_recent_items(3);
    let has_quick = !quick_bookmarks.is_empty() || !quick_recents.is_empty();
    vstack(SPACE_MD)
        .w_full()
        .max_w(px(QUICK_CTA_MAX_W))
        .items_center()
        .child(actions_row)
        .when(has_quick, |d| {
            d.child(
                vstack(QUICK_SECTION_GAP)
                    .w_full()
                    .pt(px(QUICK_SECTION_GAP))
                    .border_t_1()
                    .border_color(t.line)
                    .when(!quick_bookmarks.is_empty(), |col| {
                        col.child(section_label(loc.pick("常驻书签", "Bookmarks"), t))
                            .children(
                                quick_bookmarks
                                    .into_iter()
                                    .enumerate()
                                    .map(|(i, bm)| render_empty_bookmark_row(model, i, bm, t)),
                            )
                    })
                    .when(!quick_recents.is_empty(), |col| {
                        col.child(section_label(loc.pick("最近播放", "Recent"), t))
                            .children(
                                quick_recents
                                    .into_iter()
                                    .enumerate()
                                    .map(|(i, item)| render_empty_recent_row(model, m, i, item, t)),
                            )
                    }),
            )
        })
        .into_any_element()
}

fn render_files_empty_state(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    filter: MediaFilter,
    favorites_loading: bool,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> Stateful<Div> {
    let has_search = !m.catalog().search_query().trim().is_empty();
    let make_reset_btn = |label: &'static str| {
        bordered_button("dir-empty-reset", label, false, t).on_click(model_listener(
            model,
            |this, _, _, cx| {
                this.app.set_filter(MediaFilter::All);
                this.text_inputs.search_input.clear();
                this.clear_directory_search(cx);
            },
        ))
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
        ActiveSource::Plugin(ps) if ps.loading => empty_list_box(
            loc.pick("正在加载远程目录…", "Loading remote folder…"),
            false,
            None,
            t,
        ),
        ActiveSource::Plugin(ps) if ps.error.is_some() => {
            let retry_pid = ps.plugin_id.clone();
            let retry_sid = ps.source_id.clone();
            let retry_btn = bordered_button("dir-empty-retry", loc.pick("重试", "Retry"), false, t)
                .on_click(model_listener(model, move |this, _, _, cx| {
                    this.refresh_plugin_source(&retry_pid, &retry_sid, cx);
                }));
            empty_list_box(
                loc.pick("远程目录加载失败", "Failed to load remote folder"),
                true,
                Some(retry_btn),
                t,
            )
        }
        ActiveSource::Plugin(ps)
            if filter != MediaFilter::All || has_search || ps.remote_search_query.is_some() =>
        {
            empty_list_box(
                loc.pick("暂无匹配的目录条目", "No matching items"),
                false,
                Some(make_reset_btn(loc.pick("重置筛选", "Reset Filter"))),
                t,
            )
        }
        ActiveSource::Plugin(_) => empty_list_box(
            loc.pick("此远程目录为空", "This remote folder is empty"),
            false,
            None,
            t,
        ),
        ActiveSource::Local if m.catalog().local_dir().folder().is_none() => empty_list_box(
            loc.pick("尚未打开本地文件夹", "No folder open"),
            false,
            Some(render_empty_local_cta(model, m, loc, t, cx)),
            t,
        ),
        ActiveSource::Local
            if filter != MediaFilter::All || has_search || m.catalog().photo_filter().active() =>
        {
            empty_list_box(
                loc.pick("暂无匹配的目录条目", "No matching items"),
                false,
                Some(make_reset_btn(loc.pick("重置筛选", "Reset Filter"))),
                t,
            )
        }
        ActiveSource::Local => empty_list_box(
            loc.pick(
                "当前文件夹没有可播放的媒体",
                "No playable media in this folder",
            ),
            false,
            None,
            t,
        ),
        ActiveSource::Archive if filter != MediaFilter::All || has_search => empty_list_box(
            loc.pick("暂无匹配的目录条目", "No matching items"),
            false,
            Some(make_reset_btn(loc.pick("重置筛选", "Reset Filter"))),
            t,
        ),
        ActiveSource::Archive => empty_list_box(
            loc.pick(
                "当前压缩包没有可播放的媒体",
                "No playable media in this archive",
            ),
            false,
            None,
            t,
        ),
    }
}

fn schedule_files_list_followups(
    model: &Entity<WindowShell>,
    missing_thumbs: Vec<MediaUri>,
    videos: Option<PendingVideoThumbnails>,
    auto_load_more: Option<AutoLoadMoreKey>,
    cx: &mut App,
) {
    if missing_thumbs.is_empty() && videos.is_none() && auto_load_more.is_none() {
        return;
    }
    let weak = model.downgrade();
    cx.defer(move |cx| {
        let _ = weak.update(cx, |this, cx| {
            if !missing_thumbs.is_empty() {
                this.request_plugin_thumbnails(missing_thumbs, cx);
            }
            if let Some(videos) = videos
                && let Some(paths) = videos.into_current_paths(&this.video_preview)
            {
                this.request_local_video_thumbnails(paths, cx);
            }
            if let Some(key) = auto_load_more
                && this.catalog().dir_generation() == key.dir_generation
                && this.catalog_ui.auto_load_more_key.as_ref() != Some(&key)
            {
                this.auto_load_more_plugin_source(
                    key.plugin_id,
                    key.source_id,
                    key.folder_id,
                    key.next_page,
                    cx,
                );
            }
        });
    });
}

pub(super) fn render_sidebar_files(
    model: &Entity<WindowShell>,
    scrollbar_right_inset: f32,
    compact_header: bool,
    sidebar_w: f32,
    window: &Window,
    cx: &App,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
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
    let dir_scroll = &m.catalog_ui.dir_scroll;
    let has_source_filters = !m.plugins().source_filters().is_empty();
    let hide_dividers = m.hide_shell_dividers();

    let has_source_context = match m.catalog().active_source() {
        ActiveSource::Local => m.catalog().local_dir().folder().is_some(),
        ActiveSource::Archive => m.catalog().archive_dir().is_some(),
        ActiveSource::Plugin(_) => true,
    };
    let banner = match m.catalog().active_source() {
        ActiveSource::Local | ActiveSource::Archive => None,
        ActiveSource::Plugin(ps) => Some(source_banner(
            model,
            SourceBannerSpec {
                ps,
                has_source_filters,
                has_rows: row_count > 0,
                hide_dividers,
                compact_header,
                sidebar_w,
            },
            window,
            t,
            cx,
        )),
    };
    let login = match m.catalog().active_source() {
        ActiveSource::Plugin(ps) if !ps.authenticated && ps.auth_command_id.is_some() => {
            Some(login_card(model, ps, t, cx))
        }
        _ => None,
    };
    let error_card = if login.is_none() {
        match m.catalog().active_source() {
            ActiveSource::Plugin(ps) if !ps.loading => ps.error.as_ref().map(|err| {
                let configurable =
                    m.plugins().browsable_media_sources().into_iter().any(|s| {
                        s.plugin_id == ps.plugin_id && s.id == ps.source_id && s.configurable
                    });
                source_error_recovery_card(model, ps, err, configurable, loc, t)
            }),
            _ => None,
        }
    } else {
        None
    };
    let dimmed_last_seen = error_card.is_some() && row_count > 0;
    let filters = (error_card.is_none()
        && should_show_filter_chips(tab_counts, filter, has_source_context))
    .then(|| filter_chips(model, filter, tab_counts, loc, t, cx));

    let dragging_scroll = m
        .chrome
        .scrub
        .scrollbar_drag
        .is_some_and(|d| d.target == ScrollbarTarget::Files);
    let weak_scroll = model.downgrade();
    let scrollbar = interactive_scrollbar(
        "files-vscroll",
        dir_scroll,
        dragging_scroll,
        scrollbar_right_inset,
        t,
        move |grab_offset, _, cx| {
            let _ = weak_scroll.update(cx, |this, cx| {
                this.begin_scrollbar_drag(ScrollbarTarget::Files, grab_offset, cx);
            });
        },
    );
    let list_model = model.downgrade();
    let list = uniform_list(
        "sidebar-files-list",
        row_count,
        move |range: Range<usize>, window, cx| {
            let Some(model) = list_model.upgrade() else {
                return vec![];
            };
            let m = model.read(cx);
            let t = ThemeTokens::of(cx);
            let cur_uri = m.playback_view().current_media_uri();
            let total_rows = m.catalog().rows().len();
            let range_end = range.end;
            let focused_ix = if m.text_inputs.search_focus.is_focused(window)
                || m.catalog_ui.sidebar_kb_active
            {
                ListCursor::clamp(m.catalog_ui.dir_focus_index, total_rows)
            } else {
                None
            };
            let (plugin_loading, plugin_has_error) = match m.catalog().active_source() {
                ActiveSource::Plugin(ps) => (ps.loading, ps.error.is_some()),
                ActiveSource::Local | ActiveSource::Archive => (false, false),
            };
            let density =
                effective_sidebar_row_density(m.settings().sidebar_row_density, sidebar_w);
            let row_h = sidebar_row_height(t, density);
            let row_ctx = DirRowCtx {
                current_row: m.catalog().current_row_index(cur_uri.as_ref()),
                focused_ix,
                plugin_loading,
                plugin_has_error,
                density,
                row_h,
                loc: m.ui_locale(),
                t,
            };
            let mut missing_thumbs: Vec<MediaUri> = Vec::new();
            let mut missing_local_video_thumbs: Vec<PathBuf> = Vec::new();

            let elements: Vec<AnyElement> = range
                .map(|ix| match m.catalog().rows().get(ix).cloned() {
                    Some(row) => render_dir_row(
                        &model,
                        ix,
                        row,
                        &row_ctx,
                        &mut missing_thumbs,
                        &mut missing_local_video_thumbs,
                        cx,
                    ),
                    None => div().h(px(row_h)).into_any_element(),
                })
                .collect();

            let auto_load_more = if m.catalog().filter() == MediaFilter::All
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
                    plugin_id,
                    source_id,
                    folder_id,
                    next_page,
                };
                (m.catalog_ui.auto_load_more_key.as_ref() != Some(&key)).then_some(key)
            } else {
                None
            };
            let videos = (!missing_local_video_thumbs.is_empty())
                .then(|| m.video_preview.defer_thumbnails(missing_local_video_thumbs));
            schedule_files_list_followups(&model, missing_thumbs, videos, auto_load_more, cx);
            elements
        },
    )
    .track_scroll(dir_scroll)
    .size_full();

    let empty_view = (row_count == 0 && error_card.is_none())
        .then(|| render_files_empty_state(model, m, filter, favorites_loading, loc, t, cx));

    div()
        .w_full()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .children(banner)
        .map(|d| match login {
            Some(card) => d.child(card),
            None => d
                .children(error_card)
                .when(dimmed_last_seen, |d| {
                    d.child(
                        hbetween(QUICK_SECTION_GAP)
                            .w_full()
                            .flex_none()
                            .px(px(LAST_SEEN_PAD))
                            .pt(px(LAST_SEEN_PAD))
                            .pb(px(SPACE_XS))
                            .child(section_label(loc.pick("上次看到的内容", "Last Seen"), t))
                            .child(
                                div()
                                    .text_size(t.text_xs)
                                    .text_color(t.text_faint)
                                    .child(loc.pick("离线", "Offline")),
                            ),
                    )
                })
                .children(filters)
                .when(m.catalog().photo_filter().active(), |d| {
                    d.child(
                        hstack(SPACE_XS)
                            .px(px(LAST_SEEN_PAD))
                            .pb(px(SPACE_XS))
                            .child(
                                bordered_button(
                                    "dir-clear-photo-filter",
                                    loc.pick("清除照片筛选", "Clear photo filters"),
                                    true,
                                    t,
                                )
                                .on_click(model_listener(
                                    model,
                                    |this, _, _, cx| {
                                        this.change_photo_filter(Default::default(), cx);
                                    },
                                )),
                            ),
                    )
                })
                .child(
                    div()
                        .relative()
                        .w_full()
                        .flex_1()
                        .min_h_0()
                        .children(empty_view)
                        .when(row_count > 0, |d| {
                            d.child(
                                div()
                                    .size_full()
                                    .when(dimmed_last_seen, |inner| inner.opacity(0.45))
                                    .child(list),
                            )
                            .children(scrollbar)
                        }),
                ),
        })
}

#[cfg(test)]
mod tests {
    use iris_app::DirRow;
    use iris_core::catalog::{CatalogItem, CatalogItemKind, MediaFilter};
    use iris_core::library::Kind;
    use iris_core::media_uri::MediaUri;

    use super::rows::{
        directory_action_id, directory_row_present, item_meta, item_meta_with_description,
    };
    use super::{format_tab_count, should_show_filter_chips};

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
            source_row: None,
            unavailable: false,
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

    #[test]
    fn narrow_sidebar_collapses_multi_source_tabs_and_compacts_row_density() {
        use iris_core::settings::SidebarRowDensity;

        assert!(super::should_collapse_source_tabs(2, 271.9));
        assert!(super::should_collapse_source_tabs(4, 220.0));
        assert!(!super::should_collapse_source_tabs(1, 220.0));
        assert!(!super::should_collapse_source_tabs(3, 272.0));

        assert_eq!(
            super::effective_sidebar_row_density(SidebarRowDensity::Comfortable, 271.9),
            SidebarRowDensity::Compact
        );
        assert_eq!(
            super::effective_sidebar_row_density(SidebarRowDensity::Comfortable, 272.0),
            SidebarRowDensity::Comfortable
        );
        assert_eq!(
            super::effective_sidebar_row_density(SidebarRowDensity::Compact, 320.0),
            SidebarRowDensity::Compact
        );
    }

    #[test]
    fn directory_action_ids_follow_uri_and_stale_rows_are_rejected() {
        let first = MediaUri::Local("/tmp/first.mp4".into());
        let second = MediaUri::Local("/tmp/second.mp4".into());
        assert_eq!(
            directory_action_id("dir-fav", &first, "favorite"),
            directory_action_id("dir-fav", &first, "favorite")
        );
        assert_ne!(
            directory_action_id("dir-fav", &first, "favorite"),
            directory_action_id("dir-fav", &second, "favorite")
        );
        let rows = vec![DirRow::Item(CatalogItem {
            source_row: None,
            unavailable: false,
            uri: second.clone(),
            name: "second".into(),
            kind: CatalogItemKind::Media(Kind::Video),
            size: 0,
            modified_secs: 0,
            duration: None,
            subtitle: None,
            is_live: false,
            variants: Vec::new(),
        })];
        assert!(!directory_row_present(&rows, &first));
        assert!(directory_row_present(&rows, &second));
    }
}
