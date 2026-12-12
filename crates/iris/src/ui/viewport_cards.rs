//! Viewport child cards: pure-audio playback card, unified empty state with
//! recent `MediaUri` history, and bottom photo thumbnail filmstrip.

use super::kit::{IconSize, icon_px};

use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, IntoElement, MouseButton, ObjectFit,
    ParentElement, ScrollWheelEvent, SharedString, StatefulInteractiveElement, Styled, StyledImage,
    Window, canvas, div, img, prelude::FluentBuilder, px,
};
use iris_core::catalog::SidebarMode;
use iris_core::library::{self, Kind};
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::player::format_time;
use iris_core::store::Annotations;
use unicode_segmentation::UnicodeSegmentation;

use super::WindowShell;
use super::actions::{OpenCommandPalette, OpenFile, OpenFolder};
use super::kit::{badge_pill, bordered_button, ellipsis_text, hstack, icon, tip};
use super::plugin_runtime::annotations::{color_label_opt_name, label_swatch};
use super::state::{BrowsePage, BuiltinDialog};
use super::views::model_listener;
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};

pub(super) fn render_audio_card(
    m: &WindowShell,
    bottom_clearance: f32,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement + use<> {
    let loc = m.ui_locale();
    let mono_font = ThemeFonts::of(cx).mono;
    let session = m.playback_view();
    let st = session.state();
    let name = session
        .current()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .or_else(|| session.current_title().map(str::to_string))
        .unwrap_or_else(|| loc.pick("音频", "Audio").into());
    let status = if st.is_live {
        format!(
            "● LIVE · {}",
            if st.paused {
                loc.pick("已暂停", "Paused")
            } else {
                loc.pick("直播中", "Live")
            }
        )
    } else {
        let dur = if st.duration > 0. {
            format_time(st.duration)
        } else {
            "--:--".into()
        };
        format!(
            "{} / {} · {}",
            format_time(st.time_pos),
            dur,
            if st.paused {
                loc.pick("已暂停", "Paused")
            } else {
                loc.pick("播放中", "Playing")
            }
        )
    };
    div()
        .id("audio-card")
        .absolute()
        .inset_0()
        .when(bottom_clearance > 0., |d| d.pb(px(bottom_clearance)))
        .bg(t.window_bg)
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .w(px(400.))
                .max_w(gpui::relative(0.88))
                .p(px(20.))
                .rounded(t.radius_lg)
                .bg(t.panel)
                .border_1()
                .border_color(t.line)
                .flex()
                .flex_col()
                .items_center()
                .gap(px(12.))
                .child(
                    div()
                        .size(px((48. * t.ui_scale).round()))
                        .rounded(t.radius_md)
                        .bg(t.window_bg)
                        .border_1()
                        .border_color(t.line_strong)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon_px(
                            Icon::Music,
                            px((22. * t.ui_scale).round()),
                            t.accent,
                        )),
                )
                .child(
                    hstack(0.).w_full().child(
                        ellipsis_text(name)
                            .flex_1()
                            .text_center()
                            .text_size(t.text_lg)
                            .text_color(t.text),
                    ),
                )
                .child(
                    div()
                        .font_family(mono_font)
                        .text_size(t.text_md)
                        .text_color(if st.is_live { t.accent } else { t.text_dim })
                        .child(status),
                ),
        )
}

pub(super) fn render_media_error_card(
    model: &Entity<WindowShell>,
    bottom_clearance: f32,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let session = m.playback_view();
    let retry_uri = session.current_media_uri();
    let retry_title = session.current_title().map(str::to_string);
    let name = session
        .current()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .or_else(|| retry_title.clone())
        .or_else(|| retry_uri.as_ref().map(MediaUri::display_name))
        .unwrap_or_else(|| loc.pick("当前媒体", "Current Media").into());

    div()
        .id("media-error-card")
        .absolute()
        .inset_0()
        .when(bottom_clearance > 0., |d| d.pb(px(bottom_clearance)))
        .bg(t.window_bg)
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .w(px(420.))
                .max_w(gpui::relative(0.88))
                .p(px(20.))
                .rounded(t.radius_lg)
                .bg(t.panel)
                .border_1()
                .border_color(t.line_strong)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .flex()
                .flex_col()
                .items_center()
                .gap(px(12.))
                .child(
                    div()
                        .size(px((44. * t.ui_scale).round()))
                        .rounded(t.radius_md)
                        .bg(t.window_bg)
                        .border_1()
                        .border_color(t.danger)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon_px(Icon::Info, px((20. * t.ui_scale).round()), t.danger)),
                )
                .child(
                    div()
                        .text_size(t.text_lg)
                        .text_color(t.text)
                        .text_center()
                        .child(loc.pick("无法播放当前媒体", "Unable to play this media")),
                )
                .child(
                    hstack(0.).w_full().child(
                        ellipsis_text(name)
                            .flex_1()
                            .text_center()
                            .text_size(t.text_md)
                            .text_color(t.text_muted),
                    ),
                )
                .child(
                    div()
                        .w_full()
                        .text_center()
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .child(loc.pick(
                            "文件可能已移动、格式不受支持，或网络流连接失败。",
                            "The file may have moved, use an unsupported format, or the stream failed.",
                        )),
                )
                .child(
                    div()
                        .pt(px(2.))
                        .flex()
                        .flex_wrap()
                        .justify_center()
                        .items_center()
                        .gap(px(8.))
                        .when_some(retry_uri, |d, uri| {
                            d.child(
                                bordered_button(
                                    "media-err-retry",
                                    loc.pick("重试", "Retry"),
                                    true,
                                    t,
                                )
                                .on_click(model_listener(model, move |this, _, _, cx| {
                                    this.open_media_uri(&uri, retry_title.clone(), cx);
                                })),
                            )
                        })
                        .child(
                            bordered_button(
                                "media-err-open",
                                button_title(loc, "open_file"),
                                false,
                                t,
                            )
                            .on_click(model_listener(model, |this, _, w, cx| {
                                this.open_file(&OpenFile, w, cx);
                            })),
                        ),
                ),
        )
}

pub(super) fn render_empty_state(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    // A preset that owns the sidebar is a single-plugin mode: no local files, sources or recents.
    if m.app.exclusive_sidebar_plugin().is_some() {
        return div()
            .absolute()
            .inset_0()
            .bg(t.window_bg)
            .flex()
            .items_center()
            .justify_center()
            .px(px(24.))
            .text_size(t.text_lg)
            .text_color(t.text_dim)
            .text_center()
            .child(loc.pick(
                "从侧栏选一个开始播放",
                "Pick something in the sidebar to start playing",
            ))
            .into_any_element();
    }
    let privacy_mode = m.settings().privacy_mode;
    // The docked 浏览 home already lists the same history as 继续观看; don't repeat it here.
    let sidebar_lists_recents = m.docked_sidebar_open()
        && m.app.sidebar_mode() == SidebarMode::Browse
        && m.effective_browse_page() == BrowsePage::Home
        && !m.catalog_ui.recent_history_collapsed;
    let recents = if sidebar_lists_recents {
        Vec::new()
    } else {
        m.app.browse_home_recent_items(6)
    };
    let split_open = !cx.can_select_mixed_files_and_dirs();
    let open_local_key = m.key_hint("open_file");
    let open_folder_key = if split_open {
        m.key_hint("open_folder")
    } else {
        None
    };
    let open_url_key = m.key_hint("open_url");
    let palette_key = m.key_hint("open_palette");
    let confirm_recent = m.is_confirming("clear-recent");
    let mono_font = ThemeFonts::of(cx).mono;

    let cta_btn = |id: &'static str,
                   glyph: Icon,
                   accent_icon: bool,
                   label: &'static str,
                   key: Option<SharedString>| {
        div()
            .id(id)
            .flex_none()
            .whitespace_nowrap()
            .h(t.control_h_md)
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(8.))
            .rounded(t.radius_md)
            .bg(t.panel)
            .border_1()
            .border_color(t.line_strong)
            .text_size(t.text_md)
            .cursor_pointer()
            .hover(|s| s.bg(t.hover).border_color(t.accent))
            .active(|s| s.bg(t.selected))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(icon(
                glyph,
                IconSize::Sm,
                if accent_icon { t.accent } else { t.text_dim },
                t,
            ))
            .child(label)
            .when_some(key, |d, k| {
                d.child(
                    div()
                        .font_family(mono_font.clone())
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .child(k),
                )
            })
    };

    div()
        .absolute()
        .inset_0()
        .bg(t.window_bg)
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
        .child(
            div()
                .id("empty-state-scroll")
                .size_full()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .child(
                    div()
                        .w_full()
                        .flex_none()
                        .my_auto()
                        .px(px(24.))
                        .py(px(20.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(14.))
                        .child(
                            div()
                                .text_size(t.text_lg)
                                .text_color(t.text_dim)
                                .text_center()
                                .child(loc.pick(
                                    "拖入本地媒体 / 文件夹，或连接网络流与远程数据源",
                                    "Drop local media or folders, or connect a network stream or remote source",
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .justify_center()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    cta_btn(
                                        "open-file",
                                        Icon::FolderOpen,
                                        false,
                                        button_title(loc, "open_file"),
                                        open_local_key,
                                    )
                                    .on_click(model_listener(model, |this, _, w, cx| {
                                        this.open_file(&OpenFile, w, cx);
                                    })),
                                )
                                .when(split_open, |d| {
                                    d.child(
                                        cta_btn(
                                            "open-folder",
                                            Icon::Folder,
                                            false,
                                            button_title(
                                                loc,
                                                "open_folder",
                                            ),
                                            open_folder_key,
                                        )
                                        .on_click(model_listener(model, |this, _, w, cx| {
                                            this.open_folder(&OpenFolder, w, cx);
                                        })),
                                    )
                                })
                                .child(
                                    cta_btn(
                                        "open-remote-stream",
                                        Icon::Globe,
                                        true,
                                        super::strings::chrome::open_stream_dialog_title(loc),
                                        open_url_key,
                                    )
                                    .on_click(model_listener(model, |this, _, w, cx| {
                                        this.open_builtin_dialog(BuiltinDialog::OpenUrl, w, cx);
                                    })),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .justify_center()
                                .items_center()
                                .gap_x(px(14.))
                                .gap_y(px(4.))
                                .child(
                                    div()
                                        .id("browse-sources-link")
                                        .px(px(8.))
                                        .py(px(3.))
                                        .rounded(t.radius_sm)
                                        .flex()
                                        .items_center()
                                        .gap(px(5.))
                                        .cursor_pointer()
                                        .text_size(t.text_sm)
                                        .text_color(t.text_faint)
                                        .hover(|s| s.bg(t.hover).text_color(t.text))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .child(icon(Icon::Bookmark, IconSize::Sm, t.text_faint, t))
                                        .child(loc.pick(
                                            "管理 WebDAV / 云盘 / 插件数据源 →",
                                            "Manage WebDAV / Cloud / Plugin Sources →",
                                        ))
                                        .on_click(model_listener(model, |this, _, _, cx| {
                                            this.catalog_ui.hovered_queue_row = None;
                                            this.catalog_ui.hovered_recent_row = None;
                                            this.catalog_ui.browse_page = BrowsePage::Home;
                                            this.catalog_ui.browse_page_gen =
                                                this.catalog().dir_generation();
                                            this.set_sidebar_mode(SidebarMode::Browse, cx);
                                        })),
                                )
                                .child(
                                    div()
                                        .id("empty-open-palette")
                                        .px(px(8.))
                                        .py(px(3.))
                                        .rounded(t.radius_sm)
                                        .flex()
                                        .items_center()
                                        .gap(px(5.))
                                        .cursor_pointer()
                                        .text_size(t.text_sm)
                                        .text_color(t.text_faint)
                                        .hover(|s| s.bg(t.hover).text_color(t.text))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .child(icon(Icon::Command, IconSize::Sm, t.text_faint, t))
                                        .child(button_title(
                                            loc,
                                            "open_palette",
                                        ))
                                        .when_some(palette_key, |d, k| {
                                            d.child(
                                                div()
                                                    .font_family(mono_font.clone())
                                                    .text_size(t.text_xs)
                                                    .text_color(t.text_dim)
                                                    .child(k),
                                            )
                                        })
                                        .on_click(model_listener(model, |this, _, w, cx| {
                                            this.open_command_palette(&OpenCommandPalette, w, cx);
                                        })),
                                ),
                        )
                        .when(privacy_mode, |d| {
                            d.child(
                                div()
                                    .id("empty-privacy-pill")
                                    .mt(px(2.))
                                    .px(px(10.))
                                    .py(px(4.))
                                    .rounded_full()
                                    .bg(t.panel)
                                    .border_1()
                                    .border_color(t.line)
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .cursor_pointer()
                                    .text_size(t.text_xs)
                                    .text_color(t.text_dim)
                                    .hover(|s| s.bg(t.hover).text_color(t.text))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(t.accent))
                                    .child(loc.pick(
                                        "隐私模式已开启 · 不记录播放历史（点击关闭）",
                                        "Privacy Mode On · Playback history paused (Click to turn off)",
                                    ))
                                    .on_click(model_listener(model, |this, _, w, cx| {
                                        this.set_privacy_mode(false, Some(w), cx);
                                    })),
                            )
                        })
                        .when(!recents.is_empty(), |d| {
                            d.child(
                                div()
                                    .mt(px(4.))
                                    .w(px(560.))
                                    .max_w(gpui::relative(0.88))
                                    .rounded(t.radius_lg)
                                    .overflow_hidden()
                                    .bg(t.panel)
                                    .border_1()
                                    .border_color(t.line)
                                    .flex()
                                    .flex_col()
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .child(
                                        div()
                                            .min_h(px((f32::from(t.row_h) + 4.).max(32.)))
                                            .px(px(12.))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(10.))
                                            .border_b_1()
                                            .border_color(t.line)
                                            .child(
                                                div()
                                                    .text_size(t.text_sm)
                                                    .text_color(t.text_dim)
                                                    .child(loc.pick("继续观看", "Continue Watching")),
                                            )
                                            .child(
                                                div()
                                                    .id("clear-recent")
                                                    .px(px(6.))
                                                    .py(px(3.))
                                                    .rounded(t.radius_sm)
                                                    .text_size(t.text_xs)
                                                    .text_color(if confirm_recent {
                                                        t.danger
                                                    } else {
                                                        t.text_faint
                                                    })
                                                    .cursor_pointer()
                                                    .hover(|s| {
                                                        s.bg(t.hover).text_color(
                                                            if confirm_recent {
                                                                t.danger
                                                            } else {
                                                                t.text
                                                            },
                                                        )
                                                    })
                                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                        cx.stop_propagation();
                                                    })
                                                    .child(if confirm_recent {
                                                        loc.pick(
                                                            "再次点击确认清空",
                                                            "Click again to clear",
                                                        )
                                                    } else {
                                                        loc.pick("清空", "Clear")
                                                    })
                                                    .on_click(model_listener(
                                                        model,
                                                        |this, _, _, cx| {
                                                            if this.confirm_destructive(
                                                                "clear-recent",
                                                                cx,
                                                            ) {
                                                                this.clear_recent_and_os_history(
                                                                    cx,
                                                                );
                                                            }
                                                        },
                                                    )),
                                            ),
                                    )
                                    .children(recents.into_iter().enumerate().map(
                                        |(i, item)| {
                                            let uri = item.uri;
                                            let stored_title = item.title;
                                            let label = item.display_name;
                                            let setup = match &uri {
                                                MediaUri::Plugin { plugin_id, .. } => m.plugins().source_setup_action(plugin_id),
                                                _ => None,
                                            };
                                            let uri_remove = uri.clone();
                                            let (glyph, badge, remote) = match &uri {
                                                MediaUri::Local(p) => {
                                                    let g = match library::kind_of(p) {
                                                        Some(Kind::Video) => Icon::Video,
                                                        Some(Kind::Photo) => Icon::Photo,
                                                        Some(Kind::Audio) => Icon::Music,
                                                        None => Icon::Folder,
                                                    };
                                                    (g, None::<SharedString>, false)
                                                }
                                                MediaUri::Plugin {
                                                    plugin_id,
                                                    source_id,
                                                    ..
                                                } => (
                                                    m.plugin_source_icon(plugin_id, source_id),
                                                    Some(
                                                        m.plugin_source_badge(plugin_id, source_id),
                                                    ),
                                                    true,
                                                ),
                                                MediaUri::HttpUrl(_) => (
                                                    Icon::Link,
                                                    Some(loc.pick("网络流", "Stream").into()),
                                                    true,
                                                ),
                                            };
                                            div()
                                                .id(("recent-item", i))
                                                .h(px((f32::from(t.row_h) + 4.).max(32.)))
                                                .px(px(12.))
                                                .flex()
                                                .items_center()
                                                .gap(px(10.))
                                                .cursor_pointer()
                                                .text_size(t.text_md)
                                                .text_color(t.text_muted)
                                                .hover(|s| s.bg(t.hover).text_color(t.text))
                                                .child(icon(
                                                    glyph,
                                                    IconSize::Sm,
                                                    if remote { t.accent } else { t.text_faint },
                                                    t,
                                                ))
                                                .child(ellipsis_text(label).flex_1())
                                                .when_some(setup.map(SharedString::from).or(badge), |r, b| {
                                                    r.child(badge_pill(b, false, t, cx))
                                                })
                                                .when(setup.is_some(), |row| row
                                                    .tooltip(super::kit::tip(loc.pick("管理插件", "Manage plugins"), None))
                                                    .child(super::kit::list_row::row_action_icon(("recent-remove", i), Icon::Close, false, true, t)
                                                        .tooltip(super::kit::tip(loc.pick("从最近播放移除", "Remove from Recent"), None))
                                                        .on_click(model_listener(model, move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            if this.app.remove_recent(&uri_remove) {
                                                                let wid = this.window_id;
                                                                cx.defer(move |cx| super::window_manager::WindowManager::broadcast_store_sync(wid, cx));
                                                                this.notify_ui(cx);
                                                            }
                                                        }))))
                                                .on_click(model_listener(
                                                    model,
                                                    move |this, _, w, cx| {
                                                        if setup.is_some() && let MediaUri::Plugin { plugin_id, .. } = &uri {
    this.open_recent_plugin_settings(plugin_id, w, cx);
    return;
                                                        }
                                                        this.open_media_uri(
                                                            &uri,
                                                            stored_title.clone(),
                                                            cx,
                                                        );
                                                    },
                                                ))
                                        },
                                    )),
                            )
                        }),
                ),
        )
        .into_any_element()
}

impl WindowShell {
    pub(in crate::ui) fn photo_filmstrip_available(&self) -> bool {
        self.app.photo_filmstrip_available()
    }

    pub(in crate::ui) fn can_step_photo(&self, delta: isize) -> bool {
        self.app.can_step_photo(delta)
    }

    pub(in crate::ui) fn step_photo(&mut self, delta: isize, cx: &mut Context<Self>) -> bool {
        let Some(action) = self.app.photo_step_target(delta) else {
            return false;
        };
        self.photos.direction = delta.signum();
        self.apply_step_action(action, true, cx);
        true
    }
}

/// A preparation error does not replace the last good image. Keep its
/// identity distinct from the selected file until a successful navigation.
pub(super) fn photo_failure(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> Option<impl IntoElement> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let path = m.failed_photo_path()?;
    let filename = path.file_name()?.to_string_lossy();
    let position = m
        .app
        .selected_photo_index()
        .map(|i| format!(" · {} / {}", i + 1, m.catalog().photo_paths().len()))
        .unwrap_or_default();
    let message = if m.playback().failed_photo().is_some()
        && m.playback_view().kind() == Some(Kind::Photo)
        && !m.playback_view().is_failed()
    {
        loc.pick(
            "无法读取，仍显示上一张",
            "Cannot read photo. Showing previous image",
        )
    } else {
        loc.pick("无法读取照片", "Cannot read photo")
    };
    let retry = path.to_owned();
    Some(
        div()
            .absolute()
            .left_0()
            .right_0()
            .top(px(if m.show_minimal_top_bar() { 50. } else { 12. }))
            .px(px(12.))
            .flex()
            .justify_center()
            .child(
                hstack(8.)
                    .id("photo-open-error")
                    .max_w_full()
                    .min_w_0()
                    .bg(t.card_bg)
                    .rounded(t.radius_md)
                    .border_1()
                    .border_color(t.line)
                    .px(px(12.))
                    .py(px(8.))
                    .text_color(t.text)
                    .text_size(t.text_sm)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(ellipsis_text(format!("{message}{position}")))
                            .child(ellipsis_text(filename.into_owned()).text_color(t.text_dim)),
                    )
                    .child(
                        bordered_button("retry-photo", loc.pick("重试", "Retry"), false, t)
                            .on_click(model_listener(model, move |this, _, _, cx| {
                                this.open_path(&retry, cx)
                            })),
                    )
                    .when(m.can_step_photo(1), |bar| {
                        bar.child(
                            bordered_button("skip-photo", loc.pick("下一张", "Next"), true, t)
                                .on_click(model_listener(model, |this, _, _, cx| {
                                    this.step_photo(1, cx);
                                })),
                        )
                    }),
            ),
    )
}

pub(super) fn photo_filmstrip_window_len(avail_w: f32) -> usize {
    if !avail_w.is_finite() {
        return 0;
    }
    // 56 px per card, 4 px between cards, 10 px for the frame. Allow a smaller
    // margin in narrow windows, but never put a card past the viewport edge.
    let fit = ((avail_w - 6.) / 60.).floor() as usize;
    (((avail_w - 32.) / 60.).floor().clamp(3., 11.) as usize).min(fit)
}

fn filmstrip_file_label(name: &str, budget: usize) -> String {
    let name = name.replace(['\r', '\n', '\t'], " ");
    let graphemes: Vec<_> = name.graphemes(true).collect();
    if graphemes.len() <= budget {
        return name;
    }
    let tail = budget.saturating_sub(1) / 2;
    let head = budget / 2;
    format!(
        "{}…{}",
        graphemes[..head].concat(),
        graphemes[graphemes.len() - tail..].concat()
    )
}

fn filmstrip_position(
    index: usize,
    total: usize,
    mark: Option<&Annotations>,
    loc: UiLocale,
) -> String {
    let mut hint = format!("{index} / {total}");
    if let Some(mark) = mark {
        if mark.rating > 0 {
            hint.push_str(&format!(" · {}★", mark.rating));
        }
        if mark.rejected {
            hint.push_str(loc.pick(" · 已淘汰", " · Rejected"));
        }
        if mark.color.is_some() {
            hint.push_str(" · ");
            hint.push_str(color_label_opt_name(loc, mark.color));
        }
    }
    hint
}

pub(super) fn filmstrip_mark(mark: &Annotations) -> gpui::Div {
    // Keep a single small, high-contrast corner over arbitrary image colours.
    hstack(2.)
        .absolute()
        .bottom(px(1.))
        .left(px(1.))
        .h(px(13.))
        .px(px(3.))
        .rounded(px(3.))
        .bg(gpui::rgba(0x0C0D11D9))
        .when(mark.rejected, |badge| {
            badge.child(icon_px(Icon::Close, px(10.), gpui::rgb(0xFF8578)))
        })
        .when_some(mark.color, |badge, color| {
            badge.child(div().size(px(7.)).rounded_full().bg(label_swatch(color)))
        })
        .when(mark.rating > 0, |badge| {
            badge
                .text_size(px(10.))
                .line_height(px(12.))
                .text_color(gpui::white())
                .child(icon_px(Icon::StarFill, px(9.), gpui::rgb(0xFFCF67)))
                .child(mark.rating.to_string())
        })
}

pub(super) fn render_photo_filmstrip(
    model: &Entity<WindowShell>,
    window: &Window,
    t: ThemeTokens,
    cx: &App,
) -> Option<impl IntoElement> {
    let m = model.read(cx);
    let photos = m.catalog().photo_paths();
    if photos.len() < 2 {
        return None;
    }
    let cur_ix = m.app.selected_photo_index()?;
    let vp_w = f32::from(window.viewport_size().width);
    let pres = m.shell_presentation();
    let sidebar_w = if m.docked_sidebar_open() {
        m.effective_sidebar_width_for(vp_w, false)
    } else {
        0.
    };
    let window_len = photo_filmstrip_window_len((vp_w - sidebar_w).max(0.));
    if window_len == 0 {
        return None;
    }
    let start = cur_ix
        .saturating_sub(window_len / 2)
        .min(photos.len().saturating_sub(window_len));
    let slice = &photos[start..(start + window_len).min(photos.len())];
    let bottom = if pres.dock_floating && m.chrome.chrome_visible {
        let extra = if pres.floating_dock.margin_bottom > 0. {
            pres.floating_dock.margin_bottom + 8.
        } else {
            12.
        };
        m.effective_dock_height(t) + extra
    } else {
        10.
    };
    let strip_slot = m.chrome.probes.filmstrip_bounds.clone();
    // Look up only the visible files in the existing in-memory snapshot.
    let marks = m
        .app
        .can_access_photo_annotations()
        .then(|| m.catalog().store());
    Some(
        div()
            .absolute()
            .bottom(px(bottom))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .id("photo-filmstrip")
                    .relative()
                    .p(px(4.))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .rounded(t.radius_lg)
                    .bg(t.overlay)
                    .border_1()
                    .border_color(t.line)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .on_scroll_wheel(model_listener(
                        model,
                        |this, ev: &ScrollWheelEvent, _, cx| {
                            let delta = ev.delta.pixel_delta(px(20.));
                            let (dx, dy) = (f32::from(delta.x) as f64, f32::from(delta.y) as f64);
                            let raw = if dx.abs() > dy.abs() { dx } else { dy };
                            let step: isize = if ev.delta.precise() {
                                this.chrome.scrub.wheel_accum += raw;
                                if this.chrome.scrub.wheel_accum.abs() >= 36. {
                                    let dir = if this.chrome.scrub.wheel_accum < 0. {
                                        1
                                    } else {
                                        -1
                                    };
                                    this.chrome.scrub.wheel_accum = 0.;
                                    dir
                                } else {
                                    0
                                }
                            } else if raw < 0. {
                                1
                            } else if raw > 0. {
                                -1
                            } else {
                                0
                            };
                            if step != 0 {
                                this.step_photo(step, cx);
                            }
                            cx.stop_propagation();
                        },
                    ))
                    .child(
                        canvas(move |b, _, _| strip_slot.set(Some(b)), |_, _, _, _| {})
                            .absolute()
                            .inset_0()
                            .size_full(),
                    )
                    .children(slice.iter().enumerate().map(|(offset, path)| {
                        let is_cur = start + offset == cur_ix;
                        let p_open = path.clone();
                        let thumb = m.catalog_ui.thumbs.get(path);
                        let mark = marks
                            .and_then(|store| store.annotations(&MediaUri::from(path.as_path())))
                            .filter(|a| a.rejected || a.rating != 0 || a.color.is_some());
                        let position = filmstrip_position(
                            start + offset + 1,
                            photos.len(),
                            mark,
                            m.ui_locale(),
                        );
                        let name_w =
                            vp_w - 56. - position.chars().count() as f32 * f32::from(t.text_sm);
                        let budget = (name_w / f32::from(t.text_md)).clamp(4., 64.) as usize;
                        let name = path.file_name().unwrap_or_default().to_string_lossy();
                        let label = filmstrip_file_label(&name, budget);
                        div()
                            .id(("thumb", start + offset))
                            .relative()
                            .w(px(56.))
                            .h(px(38.))
                            .flex_none()
                            .rounded(t.radius_sm)
                            .overflow_hidden()
                            .bg(t.window_bg)
                            .border(px(if is_cur { 2. } else { 1. }))
                            .border_color(if is_cur { t.accent } else { t.line })
                            .tooltip(tip(label, Some(position.into())))
                            .cursor_pointer()
                            .hover(|s| s.border_color(if is_cur { t.accent } else { t.text_dim }))
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_click(model_listener(model, move |this, _, _, cx| {
                                let selected = this
                                    .playback()
                                    .pending_path()
                                    .or_else(|| this.playback_view().current());
                                if this.photo_open_failed() || selected != Some(p_open.as_path()) {
                                    this.open_path(&p_open, cx);
                                }
                            }))
                            .when_some(thumb.clone(), |d, im| {
                                d.child(img(im).size_full().object_fit(ObjectFit::Cover))
                            })
                            .when(thumb.is_none(), |d| {
                                d.child(icon(Icon::Photo, IconSize::Sm, t.text_faint, t))
                            })
                            .children(mark.map(filmstrip_mark))
                    })),
            ),
    )
}

/// Command titles carry the menu-style trailing "…"; on a plain button it reads as noise.
fn button_title(loc: iris_core::locale::UiLocale, id: &str) -> &'static str {
    super::strings::actions::action_title(loc, id).trim_end_matches('…')
}

#[cfg(test)]
mod filmstrip_tests {
    use super::{Annotations, UiLocale, filmstrip_file_label, filmstrip_position};
    use iris_core::store::ColorLabel;

    #[test]
    fn filmstrip_position_includes_only_saved_marks_and_names_the_colour() {
        let mut mark = Annotations::default();
        let hint = |a: &Annotations, loc| filmstrip_position(3, 15, Some(a), loc);
        assert_eq!(filmstrip_position(3, 15, None, UiLocale::En), "3 / 15");
        assert_eq!(hint(&mark, UiLocale::ZhHans), "3 / 15");
        mark.rating = 4;
        assert_eq!(hint(&mark, UiLocale::En), "3 / 15 · 4★");
        mark.color = Some(ColorLabel::Green);
        assert_eq!(hint(&mark, UiLocale::En), "3 / 15 · 4★ · Green");
        mark.rating = 0;
        assert_eq!(hint(&mark, UiLocale::ZhHans), "3 / 15 · 绿");
        mark.color = None;
        mark.rejected = true;
        assert_eq!(hint(&mark, UiLocale::ZhHans), "3 / 15 · 已淘汰");
        assert_eq!(hint(&mark, UiLocale::En), "3 / 15 · Rejected");
    }

    #[test]
    fn filmstrip_label_keeps_graphemes_and_extension_on_one_line() {
        assert_eq!(filmstrip_file_label("风景\n03.jpg", 12), "风景 03.jpg");
        assert_eq!(
            filmstrip_file_label("🌅e\u{301}海边的夕阳.jpg", 9),
            "🌅e\u{301}海边….jpg"
        );
    }
}
