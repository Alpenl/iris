//! Unified `Files` sidebar view: 3-variant [`iris_app::DirRow`] (`Up`, `Item(CatalogItem)`, `LoadMore`)
//! driving local directories, `MediaSource` plugins, and favorites without render mutations.

mod banner;
mod rows;

use std::ops::Range;
use std::path::PathBuf;

use gpui::{
    AnyElement, App, Div, Entity, InteractiveElement, IntoElement, ParentElement, Stateful,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px, uniform_list,
};
use iris_app::{CatalogCounts, CatalogPage, UiLocale};
use iris_core::catalog::MediaFilter;
use iris_core::media_uri::MediaUri;
use iris_core::settings::SidebarRowDensity;

use self::banner::{login_card, source_banner, source_error_recovery_card};
use self::rows::{DirRowCtx, render_dir_row};
use crate::theme::{SPACE_MD, SPACE_SM, SPACE_XS, ThemeFonts, ThemeTokens};
use crate::ui::WindowShell;
use crate::ui::kit::list_row::{interactive_scrollbar, sidebar_row_height};
use crate::ui::kit::{
    Button, ButtonSize, ButtonVariant, bordered_button, hbetween, hstack, text_label, tip,
};
use crate::ui::state::{PendingVideoThumbnails, ScrollbarTarget};
use crate::ui::strings::chrome as s_chrome;
use crate::ui::views::model_listener;

const FILTER_STRIP_PT: f32 = 5.;
const FILTER_STRIP_PB: f32 = 3.;
const FILTER_CHIP_RADIUS: f32 = 99.;
const EMPTY_BOX_PAD_X: f32 = 14.;
const EMPTY_BOX_GAP: f32 = 10.;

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

/// A selected filter must remain reachable even after the last match disappears.
fn visible_filter_chips(counts: CatalogCounts, filter: MediaFilter) -> Vec<(MediaFilter, usize)> {
    let kinds = [
        (MediaFilter::Video, counts.video),
        (MediaFilter::Photo, counts.photo),
        (MediaFilter::Audio, counts.audio),
    ];
    let mixed = kinds.iter().filter(|(_, n)| *n > 0).count() > 1;
    if filter == MediaFilter::All && !mixed && counts.favorite == 0 {
        return Vec::new();
    }
    let mut chips = vec![(MediaFilter::All, counts.total_media())];
    chips.extend(
        kinds
            .into_iter()
            .filter(|(kind, n)| filter == *kind || mixed && *n > 0),
    );
    if filter == MediaFilter::FavoritesOnly || counts.favorite > 0 {
        chips.push((MediaFilter::FavoritesOnly, counts.favorite));
    }
    chips
}

/// Empty-state presentation mode for the directory list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DirectoryEmptyNotice {
    /// No rows at all (`row_count == 0`): replace the list with the centered empty state.
    FullEmpty,
    /// Only navigation rows (subfolders / `LoadMore`) remain with zero matching media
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
    hstack(SPACE_XS)
        .w_full()
        .flex_none()
        .px(px(SPACE_SM))
        .pt(px(FILTER_STRIP_PT))
        .pb(px(FILTER_STRIP_PB))
        .flex_wrap()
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
            hbetween(SPACE_XS)
                .w_full()
                .px(px(SPACE_SM))
                .py(px(SPACE_XS))
                .rounded(t.radius_sm)
                .bg(t.panel)
                .border_1()
                .border_color(t.line)
                .flex_wrap()
                .child(
                    text_label(
                        s_chrome::media_filter_empty_label(loc, filter),
                        t.text_xs,
                        t.text_dim,
                    )
                    .min_w_0(),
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

fn empty_list_box(message: &'static str, cta: AnyElement, t: ThemeTokens) -> Stateful<Div> {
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
                        .text_color(t.text_faint)
                        .child(message),
                )
                .child(cta),
        )
}

fn loading_rows(label: &'static str, t: ThemeTokens) -> Stateful<Div> {
    div()
        .id("files-loading")
        .size_full()
        .overflow_hidden()
        .p(px(10.))
        .aria_label(label)
        .children((0..6).map(|_| {
            hstack(10.)
                .h(px(42.))
                .child(div().size(px(30.)).rounded(t.radius_sm).bg(t.card_bg))
                .child(
                    div()
                        .w(gpui::relative(0.66))
                        .h(px(9.))
                        .rounded(t.radius_sm)
                        .bg(t.card_bg),
                )
        }))
}

fn render_files_empty_state(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    filter: MediaFilter,
    favorites_loading: bool,
    loc: UiLocale,
    t: ThemeTokens,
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
    let plugin = m.catalog().visible_plugin_source();
    if favorites_loading || plugin.is_some_and(|ps| ps.loading) {
        return loading_rows(loc.pick("正在加载…", "Loading…"), t);
    }
    if has_search
        || plugin.is_some_and(|ps| ps.remote_search_query.is_some())
        || m.catalog().photo_filter().active()
    {
        return empty_list_box(
            s_chrome::media_filter_no_matches_label(loc),
            make_reset_btn(s_chrome::media_filter_reset_label(loc)),
            t,
        );
    }
    if filter != MediaFilter::All {
        return empty_list_box(
            s_chrome::media_filter_empty_label(loc, filter),
            make_reset_btn(s_chrome::media_filter_show_all_label(loc)),
            t,
        );
    }
    if let Some(ps) = plugin {
        let (pid, sid) = (ps.plugin_id.clone(), ps.source_id.clone());
        return empty_list_box(
            loc.pick("这个文件夹是空的", "This folder is empty"),
            bordered_button("dir-empty-refresh", loc.pick("刷新", "Refresh"), false, t).on_click(
                model_listener(model, move |s, _, _, cx| {
                    s.refresh_plugin_source(&pid, &sid, cx)
                }),
            ),
            t,
        );
    }
    let (message, label) = if m.catalog().visible_directory_path().is_some() {
        (
            loc.pick("这里没有能播放的文件", "No playable files here"),
            loc.pick("打开其他文件夹", "Open Another Folder"),
        )
    } else {
        (
            loc.pick("尚未打开本地文件夹", "No folder open"),
            loc.pick("打开文件夹", "Open Folder"),
        )
    };
    empty_list_box(
        message,
        bordered_button("dir-open-folder", label, false, t)
            .on_click(model_listener(model, |s, _, w, cx| s.open_folder(w, cx))),
        t,
    )
}

pub(super) fn schedule_files_list_followups(
    model: &Entity<WindowShell>,
    missing_thumbs: Vec<MediaUri>,
    videos: Option<PendingVideoThumbnails>,
    auto_load_more: Option<(u64, CatalogPage)>,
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
            if let Some((generation, page)) = auto_load_more
                && this.automatic_page() == Some((generation, &page))
            {
                this.load_catalog_page(&page, cx);
            }
        });
    });
}

pub(super) fn render_sidebar_files(
    model: &Entity<WindowShell>,
    scrollbar_right_inset: f32,
    sidebar_w: f32,
    cx: &App,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let filter = m.catalog().filter();
    let row_count = m.catalog().list_len();
    let playable_count = m.catalog().playable_count();
    let counts = m.catalog().counts();
    let favorite_count = counts.favorite;
    let favorites_loading = filter == MediaFilter::FavoritesOnly
        && m.catalog().favorite_items().is_empty()
        && favorite_count > 0;
    let dir_scroll = &m.catalog_ui.dir_scroll;
    let plugin = m.catalog().visible_plugin_source();
    let plugin_loading = plugin.is_some_and(|ps| ps.loading);
    let has_search = !m.catalog().search_query().trim().is_empty()
        || plugin.is_some_and(|ps| ps.remote_search_query.is_some());

    let banner = plugin.and_then(|ps| source_banner(model, ps, t, cx));
    let login = plugin
        .filter(|ps| !ps.authenticated && ps.auth_command_id.is_some())
        .map(|ps| login_card(model, ps, t, cx));
    // Append errors belong to the load-more row and retain its cursor.
    let error_card = plugin
        .filter(|ps| login.is_none() && !ps.loading && ps.next_page.is_none())
        .and_then(|ps| {
            let err = ps.error.as_ref()?;
            let configurable = m
                .plugins()
                .browsable_media_sources()
                .into_iter()
                .any(|s| s.plugin_id == ps.plugin_id && s.id == ps.source_id && s.configurable);
            Some(source_error_recovery_card(
                model,
                ps,
                err,
                configurable,
                loc,
                t,
            ))
        });
    let dimmed_last_seen =
        error_card.is_some() && row_count > 0 && plugin.is_some_and(|ps| ps.stale_listing);
    let chips = if error_card.is_none() {
        visible_filter_chips(counts, filter)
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
            let total_rows = m.catalog().list_len();
            let range_end = range.end;
            let focused_ix = if m.text_inputs.search_focus.is_focused(window)
                || m.catalog_ui.sidebar_kb_active
            {
                m.directory_focus_index()
            } else {
                None
            };
            let density =
                effective_sidebar_row_density(m.settings().sidebar_row_density, sidebar_w);
            let row_h = sidebar_row_height(t, density);
            let row_ctx = DirRowCtx {
                generation: m.catalog().dir_generation(),
                current_row: m.catalog().current_row_index(cur_uri.as_ref()),
                view: m
                    .catalog()
                    .visible_source()
                    .and_then(|source| m.plugins().live_browse_view(source)),
                focused_ix,
                density,
                row_h,
                loc: m.ui_locale(),
                t,
            };
            let mut missing_thumbs: Vec<MediaUri> = Vec::new();
            let mut missing_local_video_thumbs: Vec<PathBuf> = Vec::new();

            let elements: Vec<AnyElement> = range
                .map(|ix| ix + m.catalog().list_offset())
                .map(|ix| match m.catalog().row_at(ix) {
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

            let auto_load_more = if range_end >= total_rows {
                m.automatic_page()
                    .map(|(generation, page)| (generation, page.clone()))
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
        .then(|| render_files_empty_state(model, m, filter, favorites_loading, loc, t));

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
                .children(filters)
                .children(inline_empty)
                .when(m.catalog().photo_filter().active(), |d| {
                    d.child(
                        hstack(SPACE_XS).px(px(SPACE_SM)).pb(px(SPACE_XS)).child(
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
                            .child(scrollbar)
                        }),
                ),
        })
}

#[cfg(test)]
mod tests {
    use iris_app::CatalogCounts;
    use iris_core::catalog::{CatalogItem, CatalogItemKind, MediaFilter};
    use iris_core::library::Kind;
    use iris_core::media_uri::MediaUri;

    use super::rows::{RowTarget, item_meta_with_description};
    use super::{
        DirectoryEmptyNotice, directory_empty_notice, format_tab_count, media_filter_chip_id,
        visible_filter_chips,
    };
    use crate::ui::nav::ListCursor;

    #[test]
    fn filter_chips_only_show_mixed_kinds_favorites_or_active_filters() {
        use MediaFilter::*;
        let empty = CatalogCounts::default();
        let video = CatalogCounts { video: 3, ..empty };
        assert!(visible_filter_chips(empty, All).is_empty());
        assert!(visible_filter_chips(video, All).is_empty());
        assert_eq!(
            visible_filter_chips(
                CatalogCounts {
                    favorite: 1,
                    ..video
                },
                All
            ),
            vec![(All, 3), (FavoritesOnly, 1)]
        );
        assert_eq!(
            visible_filter_chips(CatalogCounts { photo: 2, ..video }, Audio),
            vec![(All, 5), (Video, 3), (Photo, 2), (Audio, 0)]
        );
        assert_eq!(
            visible_filter_chips(empty, FavoritesOnly),
            vec![(All, 0), (FavoritesOnly, 0)]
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

    fn media_item(subtitle: Option<&str>, duration: Option<f64>) -> CatalogItem {
        CatalogItem {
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
        }
    }

    #[test]
    fn item_meta_formats_subtitle_and_duration_cleanly() {
        let meta = |subtitle, duration, description| {
            item_meta_with_description(&media_item(subtitle, duration), description)
        };
        assert_eq!(
            meta(Some("1080p"), Some(125.0), None),
            Some("1080p · 02:05".into())
        );
        assert_eq!(meta(Some("Author"), None, None), Some("Author".into()));
        assert_eq!(meta(None, Some(3661.0), None), Some("1:01:01".into()));
        assert_eq!(meta(Some("  "), Some(0.0), None), None);
        assert_eq!(
            meta(None, Some(90.0), Some("Season 1 Premiere")),
            Some("Season 1 Premiere · 01:30".into())
        );
        assert_eq!(
            meta(
                Some("1080p"),
                Some(90.0),
                Some("Ignored when subtitle present")
            ),
            Some("1080p · 01:30".into())
        );
        assert_eq!(meta(None, None, Some("  ")), None);
    }

    #[test]
    fn narrow_sidebar_compacts_row_density() {
        use iris_core::settings::SidebarRowDensity;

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
    fn directory_action_ids_follow_uri() {
        let favorite = |uri| {
            let item = CatalogItem {
                uri,
                ..media_item(None, None)
            };
            RowTarget::new(&item, 1).action_id("dir-fav", None, "favorite")
        };
        let first = MediaUri::Local("/tmp/first.mp4".into());
        let second = MediaUri::Local("/tmp/second.mp4".into());
        assert_eq!(favorite(first.clone()), favorite(first.clone()));
        assert_ne!(favorite(first), favorite(second));
        let plugin = |id: &str| MediaUri::Plugin {
            plugin_id: "vendor.source".into(),
            source_id: "video".into(),
            entry_id: id.into(),
        };
        let mut item = CatalogItem {
            uri: plugin("same-row"),
            ..media_item(None, None)
        };
        let save = |item: &CatalogItem, generation, view| {
            RowTarget::new(item, generation).action_id(
                "dir-entry-act",
                Some(iris_api::v2::Id(view)),
                "save",
            )
        };
        let id = save(&item, 1, 1);
        assert_ne!(id, save(&item, 1, 2));
        assert_ne!(id, save(&item, 2, 1));
        item.name = "Renamed".into();
        assert_eq!(id, save(&item, 1, 1));
        item.uri = plugin("movie");
        item.source_row = Some(Box::new(plugin("same-row")));
        let id = save(&item, 1, 1);
        item.source_row = Some(Box::new(plugin("other-row")));
        assert_ne!(id, save(&item, 1, 1));
        item.source_row = Some(Box::new(plugin("same-row")));
        item.uri = plugin("replacement");
        assert_ne!(id, save(&item, 1, 1));
    }
}
