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
use iris_app::{ActiveSource, BrowseRecentItem, CatalogCounts, DirRow, UiLocale};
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
use crate::ui::strings::chrome as s_chrome;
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

fn media_filter_chip_id(filter: MediaFilter) -> (&'static str, usize) {
    let slot = match filter {
        MediaFilter::All => 0,
        MediaFilter::Video => 1,
        MediaFilter::Photo => 2,
        MediaFilter::Audio => 3,
        MediaFilter::FavoritesOnly => 4,
    };
    ("dir-ftab", slot)
}

/// Computes the ordered `(filter, count)` chips shown above the directory listing.
///
/// Whenever a directory/source is open (`has_source_context`), always offers the core
/// `All` / `Videos` / `Photos` controls so users can separate mixed media or pre-select
/// a media type before entering subfolders, while appending `Audio` and `Fav` only when
/// items exist or that filter is active.
pub(super) fn visible_filter_chips(
    counts: CatalogCounts,
    filter: MediaFilter,
    has_source_context: bool,
) -> Vec<(MediaFilter, usize)> {
    if !has_source_context {
        if filter == MediaFilter::All && counts.favorite == 0 {
            return Vec::new();
        }
        let mut chips = vec![(MediaFilter::All, counts.total_media())];
        match filter {
            MediaFilter::Video => chips.push((MediaFilter::Video, counts.video)),
            MediaFilter::Photo => chips.push((MediaFilter::Photo, counts.photo)),
            MediaFilter::Audio => chips.push((MediaFilter::Audio, counts.audio)),
            MediaFilter::All | MediaFilter::FavoritesOnly => {}
        }
        if counts.favorite > 0 || filter == MediaFilter::FavoritesOnly {
            chips.push((MediaFilter::FavoritesOnly, counts.favorite));
        }
        return chips;
    }

    let mut chips = Vec::with_capacity(5);
    chips.push((MediaFilter::All, counts.total_media()));
    chips.push((MediaFilter::Video, counts.video));
    chips.push((MediaFilter::Photo, counts.photo));
    if counts.audio > 0 || filter == MediaFilter::Audio {
        chips.push((MediaFilter::Audio, counts.audio));
    }
    if counts.favorite > 0 || filter == MediaFilter::FavoritesOnly {
        chips.push((MediaFilter::FavoritesOnly, counts.favorite));
    }
    chips
}

/// Empty-state presentation mode for the directory list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DirectoryEmptyNotice {
    /// No rows at all (`row_count == 0`): replace the list with the centered empty state.
    FullEmpty,
    /// Only navigation rows (`..` / subfolders / `LoadMore`) remain with zero matching media
    /// under an active media-type filter: show a compact inline reset bar while keeping folder
    /// navigation clickable below.
    InlineFilterEmpty(MediaFilter),
    /// Normal populated list or error card.
    None,
}

pub(super) fn directory_empty_notice(
    row_count: usize,
    playable_count: usize,
    filter: MediaFilter,
    has_search: bool,
    photo_filter_active: bool,
    plugin_loading: bool,
    has_error: bool,
) -> DirectoryEmptyNotice {
    if has_error {
        return DirectoryEmptyNotice::None;
    }
    if row_count == 0 {
        return DirectoryEmptyNotice::FullEmpty;
    }
    if playable_count == 0
        && !plugin_loading
        && !has_search
        && !photo_filter_active
        && matches!(
            filter,
            MediaFilter::Video | MediaFilter::Photo | MediaFilter::Audio
        )
    {
        return DirectoryEmptyNotice::InlineFilterEmpty(filter);
    }
    DirectoryEmptyNotice::None
}

fn filter_chips(
    model: &Entity<WindowShell>,
    filter: MediaFilter,
    chips: Vec<(MediaFilter, usize)>,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    let mono_font = ThemeFonts::of(cx).mono;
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
        .children(chips.into_iter().map(|(f, cnt)| {
            let active = f == filter;
            let lbl = s_chrome::media_filter_label(loc, f);
            let count_str = format_tab_count(cnt);
            Button::text(
                media_filter_chip_id(f),
                lbl,
                ButtonVariant::Chip,
                ButtonSize::Xs,
                t,
            )
            .selected(active)
            .px(px(SPACE_SM))
            .gap(px(SPACE_XS))
            .rounded(px(FILTER_CHIP_RADIUS))
            .when(!active, |b| b.border_color(t.line).text_color(t.text_dim))
            .tooltip(tip(format!("{lbl} ({cnt})"), None))
            .when_some(count_str, |b, compact| {
                b.child(
                    div()
                        .font_family(mono_font.clone())
                        .text_color(if active { t.accent } else { t.text_faint })
                        .child(compact),
                )
            })
            .on_click(model_listener(model, move |this, _, _, cx| {
                this.select_directory_filter(f, cx);
            }))
        }))
}

fn inline_filter_empty_bar(
    model: &Entity<WindowShell>,
    filter: MediaFilter,
    loc: UiLocale,
    t: ThemeTokens,
) -> Div {
    div()
        .w_full()
        .flex_none()
        .px(px(SPACE_SM))
        .pb(px(SPACE_XS))
        .child(
            div()
                .w_full()
                .px(px(SPACE_SM))
                .py(px(SPACE_XS))
                .rounded(t.radius_sm)
                .bg(t.panel)
                .border_1()
                .border_color(t.line)
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(SPACE_XS))
                .child(
                    div()
                        .min_w_0()
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .child(s_chrome::media_filter_empty_label(loc, filter)),
                )
                .child(
                    Button::text(
                        "dir-inline-filter-reset",
                        s_chrome::media_filter_show_all_label(loc),
                        ButtonVariant::Chip,
                        ButtonSize::Xs,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.select_directory_filter(MediaFilter::All, cx);
                    })),
                ),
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
                s_chrome::media_filter_no_matches_label(loc),
                false,
                Some(make_reset_btn(s_chrome::media_filter_reset_label(loc))),
                t,
            )
        } else {
            empty_list_box(
                s_chrome::media_filter_empty_label(loc, MediaFilter::FavoritesOnly),
                false,
                Some(make_reset_btn(s_chrome::media_filter_show_all_label(loc))),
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
        ActiveSource::Plugin(ps) if has_search || ps.remote_search_query.is_some() => {
            empty_list_box(
                s_chrome::media_filter_no_matches_label(loc),
                false,
                Some(make_reset_btn(s_chrome::media_filter_reset_label(loc))),
                t,
            )
        }
        ActiveSource::Plugin(_) if filter != MediaFilter::All => empty_list_box(
            s_chrome::media_filter_empty_label(loc, filter),
            false,
            Some(make_reset_btn(s_chrome::media_filter_show_all_label(loc))),
            t,
        ),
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
        ActiveSource::Local if has_search || m.catalog().photo_filter().active() => empty_list_box(
            s_chrome::media_filter_no_matches_label(loc),
            false,
            Some(make_reset_btn(s_chrome::media_filter_reset_label(loc))),
            t,
        ),
        ActiveSource::Local if filter != MediaFilter::All => empty_list_box(
            s_chrome::media_filter_empty_label(loc, filter),
            false,
            Some(make_reset_btn(s_chrome::media_filter_show_all_label(loc))),
            t,
        ),
        ActiveSource::Local => empty_list_box(
            loc.pick(
                "当前文件夹没有可播放的媒体",
                "No playable media in this folder",
            ),
            false,
            None,
            t,
        ),
        ActiveSource::Archive if has_search => empty_list_box(
            s_chrome::media_filter_no_matches_label(loc),
            false,
            Some(make_reset_btn(s_chrome::media_filter_reset_label(loc))),
            t,
        ),
        ActiveSource::Archive if filter != MediaFilter::All => empty_list_box(
            s_chrome::media_filter_empty_label(loc, filter),
            false,
            Some(make_reset_btn(s_chrome::media_filter_show_all_label(loc))),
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
    let playable_count = m.catalog().playable_count();
    let counts = m.catalog().counts();
    let favorite_count = counts.favorite;
    let favorites_loading = filter == MediaFilter::FavoritesOnly
        && m.catalog().favorite_items().is_empty()
        && favorite_count > 0;
    let dir_scroll = &m.catalog_ui.dir_scroll;
    let has_source_filters = !m.plugins().source_filters().is_empty();
    let hide_dividers = m.hide_shell_dividers();
    let plugin_loading = matches!(
        m.catalog().active_source(),
        ActiveSource::Plugin(ps) if ps.loading
    );
    let has_search = !m.catalog().search_query().trim().is_empty()
        || matches!(
            m.catalog().active_source(),
            ActiveSource::Plugin(ps) if ps.remote_search_query.is_some()
        );

    let has_source_context = match m.catalog().active_source() {
        ActiveSource::Local => m.catalog().local_dir().folder().is_some(),
        ActiveSource::Archive => m.catalog().archive_dir().is_some(),
        ActiveSource::Plugin(ps) => !ps.loading || row_count > 0 || filter != MediaFilter::All,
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
    let chips = if error_card.is_none() {
        visible_filter_chips(counts, filter, has_source_context)
    } else {
        Vec::new()
    };
    let filters = (!chips.is_empty()).then(|| filter_chips(model, filter, chips, loc, t, cx));
    let empty_notice = directory_empty_notice(
        row_count,
        playable_count,
        filter,
        has_search,
        m.catalog().photo_filter().active(),
        plugin_loading,
        error_card.is_some(),
    );
    let inline_empty = match empty_notice {
        DirectoryEmptyNotice::InlineFilterEmpty(active_filter) => {
            Some(inline_filter_empty_bar(model, active_filter, loc, t))
        }
        DirectoryEmptyNotice::FullEmpty | DirectoryEmptyNotice::None => None,
    };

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

    let empty_view = matches!(empty_notice, DirectoryEmptyNotice::FullEmpty)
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
                .children(inline_empty)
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
    use iris_app::{CatalogCounts, DirRow};
    use iris_core::catalog::{CatalogItem, CatalogItemKind, MediaFilter};
    use iris_core::library::Kind;
    use iris_core::media_uri::MediaUri;

    use super::rows::{
        directory_action_id, directory_row_present, item_meta, item_meta_with_description,
    };
    use super::{
        DirectoryEmptyNotice, directory_empty_notice, format_tab_count, media_filter_chip_id,
        visible_filter_chips,
    };
    use crate::ui::nav::ListCursor;

    #[test]
    fn filter_chips_show_core_controls_when_source_open_and_hide_when_idle() {
        let empty = CatalogCounts::default();

        // Fresh launch without an open folder or favorites: hidden unless a filter is active.
        assert!(visible_filter_chips(empty, MediaFilter::All, false).is_empty());
        assert_eq!(
            visible_filter_chips(empty, MediaFilter::FavoritesOnly, false),
            vec![(MediaFilter::All, 0), (MediaFilter::FavoritesOnly, 0)]
        );
        assert_eq!(
            visible_filter_chips(
                CatalogCounts {
                    favorite: 3,
                    ..empty
                },
                MediaFilter::All,
                false,
            ),
            vec![(MediaFilter::All, 0), (MediaFilter::FavoritesOnly, 3)]
        );

        // Open directory (even empty or single-kind): always shows `All` / `Video` / `Photo`.
        assert_eq!(
            visible_filter_chips(empty, MediaFilter::All, true),
            vec![
                (MediaFilter::All, 0),
                (MediaFilter::Video, 0),
                (MediaFilter::Photo, 0),
            ]
        );
        assert_eq!(
            visible_filter_chips(CatalogCounts { video: 12, ..empty }, MediaFilter::All, true,),
            vec![
                (MediaFilter::All, 12),
                (MediaFilter::Video, 12),
                (MediaFilter::Photo, 0),
            ]
        );

        // Mixed directory with audio and favorites appends `Audio` and `Fav` in stable order.
        assert_eq!(
            visible_filter_chips(
                CatalogCounts {
                    video: 3,
                    audio: 1,
                    photo: 4,
                    favorite: 2,
                },
                MediaFilter::All,
                true,
            ),
            vec![
                (MediaFilter::All, 8),
                (MediaFilter::Video, 3),
                (MediaFilter::Photo, 4),
                (MediaFilter::Audio, 1),
                (MediaFilter::FavoritesOnly, 2),
            ]
        );

        // Active `Audio` filter stays visible even if current folder has 0 audio files.
        assert_eq!(
            visible_filter_chips(
                CatalogCounts {
                    video: 2,
                    photo: 1,
                    ..empty
                },
                MediaFilter::Audio,
                true,
            ),
            vec![
                (MediaFilter::All, 3),
                (MediaFilter::Video, 2),
                (MediaFilter::Photo, 1),
                (MediaFilter::Audio, 0),
            ]
        );

        // Every filter variant maps to a unique, stable chip ElementId.
        let ids: std::collections::HashSet<_> = [
            MediaFilter::All,
            MediaFilter::Video,
            MediaFilter::Photo,
            MediaFilter::Audio,
            MediaFilter::FavoritesOnly,
        ]
        .into_iter()
        .map(media_filter_chip_id)
        .collect();
        assert_eq!(ids.len(), 5);
    }

    #[test]
    fn empty_notice_distinguishes_full_empty_from_navigation_only_filtered_folders() {
        // Error card suppresses all empty notices.
        assert_eq!(
            directory_empty_notice(0, 0, MediaFilter::Video, false, false, false, true),
            DirectoryEmptyNotice::None
        );
        // Zero rows (e.g. root folder or unmatched search): centered FullEmpty.
        assert_eq!(
            directory_empty_notice(0, 0, MediaFilter::Video, false, false, false, false),
            DirectoryEmptyNotice::FullEmpty
        );
        assert_eq!(
            directory_empty_notice(0, 0, MediaFilter::All, true, false, false, false),
            DirectoryEmptyNotice::FullEmpty
        );
        // Only `..` and/or subfolders remain while filtering for Video/Photo/Audio:
        // show compact inline notice so folder navigation remains clickable below.
        assert_eq!(
            directory_empty_notice(2, 0, MediaFilter::Video, false, false, false, false),
            DirectoryEmptyNotice::InlineFilterEmpty(MediaFilter::Video)
        );
        assert_eq!(
            directory_empty_notice(1, 0, MediaFilter::Photo, false, false, false, false),
            DirectoryEmptyNotice::InlineFilterEmpty(MediaFilter::Photo)
        );
        // Matching rows exist, or unfiltered folder with subfolders only, or active search match:
        // no inline empty notice.
        assert_eq!(
            directory_empty_notice(3, 2, MediaFilter::Video, false, false, false, false),
            DirectoryEmptyNotice::None
        );
        assert_eq!(
            directory_empty_notice(2, 0, MediaFilter::All, false, false, false, false),
            DirectoryEmptyNotice::None
        );
        assert_eq!(
            directory_empty_notice(1, 0, MediaFilter::Video, true, false, false, false),
            DirectoryEmptyNotice::None
        );
        // Plugin folder still loading does not flash empty notice.
        assert_eq!(
            directory_empty_notice(1, 0, MediaFilter::Video, false, false, true, false),
            DirectoryEmptyNotice::None
        );
    }

    #[test]
    fn directory_keyboard_focus_clamps_cleanly_when_filter_shrinks_or_empties_rows() {
        // Focus at row 5 under `All` (8 rows) clamps cleanly when switching to `Video` (2 rows)
        // and clears to `None` when switching to an empty filtered list (0 rows).
        assert_eq!(ListCursor::clamp(Some(5), 8), Some(5));
        assert_eq!(ListCursor::clamp(Some(5), 2), Some(1));
        assert_eq!(ListCursor::clamp(Some(5), 0), None);
        assert_eq!(ListCursor::move_by(None, 1, 2), Some(0));
        assert_eq!(ListCursor::move_by(Some(0), 1, 2), Some(1));
        assert_eq!(ListCursor::move_by(Some(1), 1, 2), Some(0));
        assert_eq!(ListCursor::move_by(None, 1, 0), None);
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
