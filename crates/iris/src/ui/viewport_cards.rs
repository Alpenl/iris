//! Viewport child cards: unified empty state with
//! recent `MediaUri` history, and bottom photo thumbnail filmstrip.

use std::rc::Rc;

use super::kit::{Button, ButtonSize, ButtonVariant, IconSize, icon_px};

use gpui::{
    AnyElement, App, Context, Div, Entity, FontWeight, InteractiveElement, IntoElement,
    MouseButton, ObjectFit, ParentElement, ScrollEvent, Stateful, StatefulInteractiveElement,
    Styled, StyledImage, Window, canvas, div, img, prelude::FluentBuilder, px,
};
use iris_core::catalog::SidebarMode;
use iris_core::library::Kind;
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::store::Annotations;
use unicode_segmentation::UnicodeSegmentation;

use super::WindowShell;
use super::kit::{bordered_button, ellipsis_text, hstack, icon, stable_element_id, tip};
use super::plugin_runtime::annotations::{color_label_opt_name, label_swatch};
use super::state::BrowsePage;
use super::views::model_listener;
use crate::assets::Icon;
use crate::theme::{SPACE_MD, SPACE_SM, SPACE_XS, ThemeFonts, ThemeTokens};

fn media_error_text(loc: UiLocale, uri: Option<&MediaUri>) -> (&'static str, &'static str) {
    match uri {
        Some(MediaUri::HttpUrl(_) | MediaUri::Plugin { .. }) => (
            loc.pick("打不开这个媒体", "Cannot open this media"),
            loc.pick("请检查网络和来源", "Check the connection and media source"),
        ),
        _ => (
            loc.pick("打不开这个文件", "Cannot open this file"),
            loc.pick(
                "可能已被移动，或格式不能播放",
                "The file may have moved or its format may be unsupported",
            ),
        ),
    }
}

const FILMSTRIP_MARK_OFFSET: f32 = 1.;
const FILMSTRIP_MARK_H: f32 = 13.;
const FILMSTRIP_MARK_PAD_X: f32 = 3.;
const FILMSTRIP_MARK_RADIUS: f32 = 3.;
const FILMSTRIP_MARK_CLOSE_ICON: f32 = 10.;
const FILMSTRIP_MARK_DOT: f32 = 7.;
const FILMSTRIP_MARK_TEXT: f32 = 10.;
const FILMSTRIP_MARK_LINE_H: f32 = 12.;
const FILMSTRIP_MARK_STAR_ICON: f32 = 9.;
const FILMSTRIP_THUMB_W: f32 = 56.;
const FILMSTRIP_THUMB_H: f32 = 38.;
const FILMSTRIP_BORDER_ACTIVE: f32 = 2.;
const FILMSTRIP_BORDER_IDLE: f32 = 1.;

// The filmstrip window is recentered on every photo change. An index-based
// ElementId would therefore reuse GPUI pointer state for a different URI when
// `start` moves. Keep identity tied to the media URI instead.
fn filmstrip_thumb_id(uri: &MediaUri) -> gpui::ElementId {
    stable_element_id("photo-filmstrip-thumb", uri)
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
    let generation = m.playback().load_generation();
    let (title, hint) = media_error_text(loc, retry_uri.as_ref());
    let name = if session.may_share_current_identity() {
        session
            .current()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .or_else(|| session.current_title().map(str::to_owned))
            .or_else(|| retry_uri.as_ref().map(MediaUri::display_name))
    } else {
        None
    }
    .unwrap_or_else(|| loc.pick("当前媒体", "Current Media").into());

    div()
        .id("media-error-card")
        .absolute()
        .inset_0()
        .when(bottom_clearance > 0., |d| d.pb(px(bottom_clearance)))
        .bg(t.window_bg)
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .max_w(gpui::relative(0.88))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .flex()
                .flex_col()
                .items_start()
                .gap(px(SPACE_SM))
                .child(div().text_size(t.text_lg).text_color(t.text).child(title))
                .child(
                    ellipsis_text(name)
                        .max_w_full()
                        .text_size(t.text_md)
                        .text_color(t.text_muted),
                )
                .child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .child(hint),
                )
                .child(
                    hstack(SPACE_SM)
                        .pt(px(SPACE_MD))
                        .flex_wrap()
                        .when_some(retry_uri, |d, uri| {
                            d.child(
                                Button::text(
                                    stable_element_id("media-err-retry", (generation, &uri)),
                                    loc.pick("重试", "Retry"),
                                    ButtonVariant::Primary,
                                    ButtonSize::Sm,
                                    t,
                                )
                                .on_click(model_listener(
                                    model,
                                    move |this, _, _, cx| {
                                        let media = this.playback_view();
                                        if this.playback().load_generation() == generation
                                            && !this.media_load_pending()
                                            && media.is_failed()
                                            && media.current_media_uri().as_ref() == Some(&uri)
                                        {
                                            let title = media.source_title().map(str::to_owned);
                                            this.open_media_uri(&uri, title, cx);
                                        }
                                    },
                                )),
                            )
                        })
                        .child(
                            bordered_button(
                                "media-err-open",
                                loc.pick("打开其他文件", "Open Another File"),
                                false,
                                t,
                            )
                            .on_click(model_listener(model, |this, _, w, cx| {
                                this.open_file(w, cx)
                            })),
                        ),
                ),
        )
}

const EMPTY_PAD_X: f32 = 24.;
const EMPTY_PAD_Y: f32 = 20.;
const EMPTY_STACK_GAP: f32 = 14.;
const HOME_RECENTS_W: f32 = 440.;
const HOME_ROW_PAD: f32 = 10.;
const HOME_TEXT_W: f32 = 340.;

/// Side of the art square and inset of the text beside it. `None` when the
/// media area is too small for both; the centered home is used instead.
fn home_split(width: f32, height: f32, scale: f32) -> Option<(f32, f32)> {
    if width < 720. * scale || height < 440. * scale {
        return None;
    }
    let side = height.min(width * 0.56).floor();
    Some((side, (width * 0.075).clamp(40., 96.).floor()))
}

fn render_home_content(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    recents: &[MediaUri],
    t: ThemeTokens,
    cx: &App,
) -> Div {
    let loc = m.ui_locale();
    let epoch = m.app.privacy_epoch();
    let open = |id: &'static str, action: &'static str, primary: bool| {
        let label = super::strings::actions::action_title(loc, action);
        let button = if primary {
            Button::text(id, label, ButtonVariant::Primary, ButtonSize::Md, t)
        } else {
            Button::surface(
                id,
                Some(gpui::StyleRefinement::default().bg(t.hover)),
                None,
                t,
            )
            .h(t.control_h_md)
            .px(px(SPACE_MD))
            .flex()
            .items_center()
            .text_size(t.text_md)
            .text_color(t.text_muted)
            .child(label)
        };
        button
            .stop_mouse_down(MouseButton::Left)
            .tooltip(tip(label, m.key_hint(action)))
            .on_click(model_listener(model, move |this, _, window, cx| {
                if home_is_current(this, epoch) {
                    this.dispatch_action_id(action, window, cx);
                }
            }))
    };
    div()
        .max_w_full()
        .flex_none()
        .flex()
        .flex_col()
        .items_start()
        .gap(px((20. * t.ui_scale).round()))
        .when(!recents.is_empty(), |d| d.w_full())
        .child(
            div()
                .text_size(px((22. * t.ui_scale).round()))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text)
                .child(loc.pick("把想看的拖进来", "Drop media here")),
        )
        .child(
            hstack(SPACE_SM)
                .flex_wrap()
                .child(open("open-file", "open_file", true))
                .child(open("open-remote-stream", "open_url", false)),
        )
        .when(m.settings().privacy_mode, |d| {
            d.child(
                hstack(SPACE_SM)
                    .flex_wrap()
                    .text_size(t.text_sm)
                    .text_color(t.text_muted)
                    .child(loc.pick(
                        "隐私模式开着，不记录播放",
                        "Private mode is on. History is off.",
                    ))
                    .child(
                        div()
                            .id(("empty-privacy-off", epoch))
                            .cursor_pointer()
                            .text_color(t.text)
                            .hover(|s| s.text_color(t.accent))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(loc.pick("关闭", "Turn Off"))
                            .on_click(model_listener(model, move |this, _, w, cx| {
                                if home_is_current(this, epoch) && this.settings().privacy_mode {
                                    this.set_privacy_mode(false, Some(w), cx);
                                }
                            })),
                    ),
            )
        })
        .children(render_home_recents(model, m, recents, t, cx))
}

/// Leave room for the native actions and history before sizing decorative art.
fn empty_illustration(m: &WindowShell, t: ThemeTokens, recents: usize) -> Option<Div> {
    let image = m.theme_illustration.as_ref()?;
    let ([width, height], _) = m.image_geometry();
    let row = (f32::from(t.row_h) + 4.).max(32.);
    let history = if recents == 0 {
        0.
    } else {
        (recents + 1) as f32 * row + EMPTY_STACK_GAP + SPACE_XS
    };
    let mut reserved = 164. * t.ui_scale + history;
    if m.settings().privacy_mode {
        reserved += row + EMPTY_STACK_GAP;
    }
    if width < f64::from(500. * t.ui_scale) {
        reserved += row + EMPTY_STACK_GAP;
    }
    let space = height as f32 - reserved;
    let side = space
        .min(196. * t.ui_scale)
        .min(width as f32 - 2. * EMPTY_PAD_X)
        .floor();
    if side < 64. {
        return None;
    }
    let frame = (width as f32 >= 3. * side + 2. * EMPTY_PAD_X)
        .then(|| crate::assets::custom_icon_path("illustration-frame"))
        .flatten();
    Some(
        div()
            .relative()
            .flex_none()
            .w(px(if frame.is_some() { 3. * side } else { side }))
            .h(px(side))
            .flex()
            .justify_center()
            .when_some(frame, |d, path| {
                d.child(
                    gpui::svg()
                        .absolute()
                        .inset_0()
                        .size_full()
                        .path(path)
                        .text_color(t.accent),
                )
            })
            .child(
                img(image.clone())
                    .size(px(side))
                    .rounded(t.radius_lg)
                    .object_fit(ObjectFit::Contain),
            ),
    )
}

/// A retained home button must not interrupt a subsequent load or act on
/// history from a different privacy interval.
fn home_is_current(m: &WindowShell, epoch: u64) -> bool {
    let media = m.playback_view();
    m.app.privacy_epoch() == epoch
        && !m.media_load_pending()
        && media.current().is_none()
        && media.current_uri().is_none()
        && m.app.exclusive_sidebar_plugin().is_none()
}

/// Use the same history for painting and delayed clicks. The docked
/// Browse home has its own history, and privacy mode hides both lists.
fn home_recents(m: &WindowShell) -> &[MediaUri] {
    if m.settings().privacy_mode
        || (m.docked_sidebar_open()
            && m.catalog().sidebar_mode() == SidebarMode::Browse
            && m.effective_browse_page() == BrowsePage::Home
            && !m.catalog_ui.recent_history_collapsed)
    {
        return &[];
    }
    m.catalog().store().recent()
}

fn render_empty_recent_row(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    index: usize,
    uri: &MediaUri,
    t: ThemeTokens,
    cx: &App,
) -> Stateful<Div> {
    let loc = m.ui_locale();
    let store = m.catalog().store();
    let label = store.recent_display_name(uri);
    let disp = m.classify_media_uri(uri, "");
    let setup = disp.setup.is_some();
    let position = store.resume(uri);
    let epoch = m.app.privacy_epoch();
    let current = move |m: &WindowShell, uri: &MediaUri| {
        if !home_is_current(m, epoch) || home_recents(m).get(index) != Some(uri) {
            return false;
        }
        match uri {
            MediaUri::Plugin { plugin_id, .. } => {
                m.plugins().source_setup_action(plugin_id).is_some() == setup
            }
            _ => true,
        }
    };
    let uri = uri.clone();
    let uri_remove = uri.clone();
    let row = div()
        .id(stable_element_id("recent-item", (epoch, &uri, setup)))
        .h(px((40. * t.ui_scale).round()))
        .px(px(HOME_ROW_PAD))
        .flex()
        .items_center()
        .gap(px(HOME_ROW_PAD))
        .cursor_pointer()
        .text_size(t.text_md)
        .text_color(t.text)
        .hover(|s| s.bg(t.hover))
        .child(icon(
            if matches!(uri, MediaUri::HttpUrl(_)) {
                Icon::Globe
            } else {
                disp.glyph
            },
            IconSize::Sm,
            t.text_dim,
            t,
        ))
        .when(setup, |row| {
            row.tooltip(tip(loc.pick("管理插件", "Manage Plugins"), None))
        });
    let remove =
        super::kit::list_row::row_action_icon("recent-remove", Icon::Close, false, true, t)
            .tooltip(tip(loc.pick("移除", "Remove"), None))
            .on_click(model_listener(model, move |this, _, _, cx| {
                cx.stop_propagation();
                if current(this, &uri_remove) {
                    this.remove_recent_row(index, &uri_remove, cx);
                }
            }));
    super::kit::list_row::with_hover_actions(
        row,
        HOME_ROW_PAD,
        || {
            hstack(SPACE_SM)
                .flex_1()
                .min_w_0()
                .child(ellipsis_text(label.clone()).flex_1())
                .when(position > 0., |row| {
                    row.child(
                        div()
                            .flex_none()
                            .font_family(ThemeFonts::of(cx).mono)
                            .text_size(t.text_sm)
                            .text_color(t.text_dim)
                            .child(iris_core::player::format_time(position)),
                    )
                })
        },
        None,
        remove,
    )
    .on_click(model_listener(model, move |this, _, w, cx| {
        if !current(this, &uri) {
            return;
        }
        if setup && let MediaUri::Plugin { plugin_id, .. } = &uri {
            this.open_recent_plugin_settings(plugin_id, w, cx);
            return;
        }
        let title = this.catalog().store().recent_title(&uri).map(str::to_owned);
        this.open_media_uri(&uri, title, cx);
    }))
}

fn render_clear_recents(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    t: ThemeTokens,
) -> Stateful<Div> {
    let loc = m.ui_locale();
    let epoch = m.app.privacy_epoch();
    let confirm_recent = m.is_confirming("clear-recent");
    div()
        .id(("clear-recent", epoch))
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
            s.bg(t.hover)
                .text_color(if confirm_recent { t.danger } else { t.text })
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(if confirm_recent {
            loc.pick("再点一次清空", "Click again to clear")
        } else {
            loc.pick("清空", "Clear")
        })
        .on_click(model_listener(model, move |this, _, _, cx| {
            if home_is_current(this, epoch)
                && !home_recents(this).is_empty()
                && this.confirm_destructive("clear-recent", cx)
            {
                this.clear_recent_and_os_history(cx);
            }
        }))
}

fn render_home_recents(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    recents: &[MediaUri],
    t: ThemeTokens,
    cx: &App,
) -> Option<Div> {
    if recents.is_empty() {
        return None;
    }
    let loc = m.ui_locale();
    let header = hstack(SPACE_SM)
        .pl(px(HOME_ROW_PAD))
        .pr(px(HOME_ROW_PAD - 6.))
        .pb(px(SPACE_XS))
        .text_size(t.text_sm)
        .text_color(t.text_dim)
        .child(loc.pick("最近播放", "Recently Played"));
    let list = div().mt(px(SPACE_MD)).mx(px(-HOME_ROW_PAD)).self_stretch();
    Some(
        list.flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                header
                    .justify_between()
                    .child(render_clear_recents(model, m, t)),
            )
            .children(
                recents
                    .iter()
                    .enumerate()
                    .map(|(i, uri)| render_empty_recent_row(model, m, i, uri, t, cx)),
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
    // An exclusive preset owns the sidebar and hides the local home actions.
    if m.app.exclusive_sidebar_plugin().is_some() {
        return div()
            .absolute()
            .inset_0()
            .bg(t.window_bg)
            .flex()
            .items_center()
            .justify_center()
            .px(px(EMPTY_PAD_X))
            .text_size(t.text_lg)
            .text_color(t.text_dim)
            .text_center()
            .child(loc.pick(
                "从侧栏选一个开始",
                "Pick something in the sidebar to start playing",
            ))
            .into_any_element();
    }
    let recents = home_recents(m);
    let ([width, height], _) = m.image_geometry();
    let (width, height) = (width as f32, height as f32);
    if m.theme_home_art.is_some() && (width <= 0. || height <= 0.) {
        return div()
            .absolute()
            .inset_0()
            .bg(t.window_bg)
            .into_any_element();
    }
    let art = m
        .theme_home_art
        .as_ref()
        .zip(home_split(width, height, t.ui_scale));
    let limit = if art.is_some() { 3 } else { 6 };
    let recents = &recents[..recents.len().min(limit)];
    div()
        .absolute()
        .inset_0()
        .overflow_hidden()
        .bg(t.window_bg)
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .when_some(art, |d, (image, (side, _))| {
            d.child(
                img(image.clone())
                    .absolute()
                    .right_0()
                    .bottom_0()
                    .size(px(side))
                    .object_fit(ObjectFit::Contain),
            )
        })
        .child(
            div()
                .id("empty-state-scroll")
                .relative()
                .size_full()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex_none()
                        .my_auto()
                        .py(px(EMPTY_PAD_Y))
                        .flex()
                        .flex_col()
                        .gap(px(EMPTY_STACK_GAP))
                        .map(|column| match art {
                            Some((_, (side, inset))) => column
                                .ml(px(inset))
                                .w(px(
                                    (HOME_TEXT_W * t.ui_scale).min(width - inset - side * 0.86)
                                ))
                                .items_start(),
                            None => column
                                .items_center()
                                .px(px(EMPTY_PAD_X))
                                .children(empty_illustration(m, t, recents.len())),
                        })
                        .child(
                            div()
                                .w(px(HOME_RECENTS_W * t.ui_scale))
                                .max_w_full()
                                .flex()
                                .when(art.is_none() && recents.is_empty(), |d| d.justify_center())
                                .child(render_home_content(model, m, recents, t, cx)),
                        ),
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
    let uri = m.failed_photo_uri()?;
    let filename = uri.display_name();
    let position = m
        .app
        .selected_photo_index()
        .map(|i| format!(" · {} / {}", i + 1, m.catalog().photos_from(0).len()))
        .unwrap_or_default();
    let message = if m.playback().failed_photo_uri().is_some()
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
    let generation = m.playback().load_generation();
    let failure = super::kit::stable_ui_hash((generation, &uri));
    let uri = Rc::new(uri.into_owned());
    let button = |next: bool| {
        let (id, label) = if next {
            ("skip-photo", loc.pick("下一张", "Next"))
        } else {
            ("retry-photo", loc.pick("重试", "Retry"))
        };
        let uri = uri.clone();
        bordered_button((id, failure), label, next, t).on_click(model_listener(
            model,
            move |this, _, _, cx| {
                if this.playback().load_generation() != generation
                    || this.media_load_pending()
                    || this.failed_photo_uri().as_deref() != Some(uri.as_ref())
                {
                    return;
                }
                if next {
                    this.step_photo(1, cx);
                } else {
                    this.open_media_uri(&uri, None, cx);
                }
            },
        ))
    };
    Some(
        div()
            .absolute()
            .left_0()
            .right_0()
            .top(px(m
                .shell_presentation()
                .inspector_top(m.is_fullscreen(), &t)))
            .px(px(SPACE_MD))
            .flex()
            .justify_center()
            .child(
                hstack(SPACE_SM)
                    .id("photo-open-error")
                    .max_w_full()
                    .min_w_0()
                    .bg(t.card_bg)
                    .rounded(t.radius_md)
                    .border_1()
                    .border_color(t.line)
                    .px(px(SPACE_MD))
                    .py(px(SPACE_SM))
                    .text_color(t.text)
                    .text_size(t.text_sm)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(ellipsis_text(format!("{message}{position}")))
                            .child(ellipsis_text(filename).text_color(t.text_dim)),
                    )
                    .child(button(false))
                    .when(m.can_step_photo(1), |bar| bar.child(button(true))),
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

/// A click can be delivered from a filmstrip row rendered before a directory refresh.
/// Require both the same catalog generation and membership in the current photo snapshot
/// before opening the captured URI.
fn filmstrip_uri_is_current<'a>(
    expected_generation: u64,
    current_generation: u64,
    photos: impl IntoIterator<Item = &'a MediaUri>,
    uri: &MediaUri,
) -> bool {
    expected_generation == current_generation && photos.into_iter().any(|photo| photo == uri)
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
        .bottom(px(FILMSTRIP_MARK_OFFSET))
        .left(px(FILMSTRIP_MARK_OFFSET))
        .h(px(FILMSTRIP_MARK_H))
        .px(px(FILMSTRIP_MARK_PAD_X))
        .rounded(px(FILMSTRIP_MARK_RADIUS))
        .bg(gpui::rgba(0x0C0D11D9))
        .when(mark.rejected, |badge| {
            badge.child(icon_px(
                Icon::Close,
                px(FILMSTRIP_MARK_CLOSE_ICON),
                gpui::rgb(0xFF8578),
            ))
        })
        .when_some(mark.color, |badge, color| {
            badge.child(
                div()
                    .size(px(FILMSTRIP_MARK_DOT))
                    .rounded_full()
                    .bg(label_swatch(color)),
            )
        })
        .when(mark.rating > 0, |badge| {
            badge
                .text_size(px(FILMSTRIP_MARK_TEXT))
                .line_height(px(FILMSTRIP_MARK_LINE_H))
                .text_color(gpui::white())
                .child(icon_px(
                    Icon::StarFill,
                    px(FILMSTRIP_MARK_STAR_ICON),
                    gpui::rgb(0xFFCF67),
                ))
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
    let total = m.catalog().photos_from(0).len();
    if total < 2 {
        return None;
    }
    let cur_ix = m.app.selected_photo_index()?;
    let strip_generation = m.catalog().dir_generation();
    let vp_w = f32::from(window.viewport_size().width);
    let pres = m.shell_presentation();
    let sidebar_w = m.docked_sidebar_width(vp_w);
    let window_len = photo_filmstrip_window_len((vp_w - sidebar_w).max(0.));
    if window_len == 0 {
        return None;
    }
    let start = cur_ix
        .saturating_sub(window_len / 2)
        .min(total.saturating_sub(window_len));
    let slice = m.catalog().photos_from(start).take(window_len);
    let bottom = if m.dock_is_flow_docked() {
        12.
    } else if m.dock_is_visible() {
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
                    .p(px(SPACE_XS))
                    .flex()
                    .items_center()
                    .gap(px(SPACE_XS))
                    .rounded(t.radius_lg)
                    .bg(t.overlay)
                    .border_1()
                    .border_color(t.line)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .on_scroll(model_listener(model, |this, ev: &ScrollEvent, _, cx| {
                        let step = -this
                            .chrome
                            .scrub
                            .wheel_delta(ev, super::state::WheelTarget::Filmstrip)
                            as isize;
                        if step != 0 {
                            this.step_photo(step, cx);
                        }
                        cx.stop_propagation();
                    }))
                    .child(
                        canvas(move |b, _, _| strip_slot.set(Some(b)), |_, _, _, _| {})
                            .absolute()
                            .inset_0()
                            .size_full(),
                    )
                    .children(slice.enumerate().map(|(offset, uri)| {
                        let is_cur = start + offset == cur_ix;
                        let u_open = uri.clone();
                        let thumb = m.catalog_ui.thumbs.get(uri);
                        let mark = marks
                            .and_then(|store| store.annotations(uri))
                            .filter(|a| a.rejected || a.rating != 0 || a.color.is_some());
                        let position =
                            filmstrip_position(start + offset + 1, total, mark, m.ui_locale());
                        let name_w =
                            vp_w - 56. - position.chars().count() as f32 * f32::from(t.text_sm);
                        let budget = (name_w / f32::from(t.text_md)).clamp(4., 64.) as usize;
                        let name = uri.display_name();
                        let label = filmstrip_file_label(&name, budget);
                        div()
                            .id(filmstrip_thumb_id(uri))
                            .relative()
                            .w(px(FILMSTRIP_THUMB_W))
                            .h(px(FILMSTRIP_THUMB_H))
                            .flex_none()
                            .rounded(t.radius_sm)
                            .overflow_hidden()
                            .bg(t.window_bg)
                            .border(px(if is_cur {
                                FILMSTRIP_BORDER_ACTIVE
                            } else {
                                FILMSTRIP_BORDER_IDLE
                            }))
                            .border_color(if is_cur { t.accent } else { t.line })
                            .tooltip(tip(label, Some(position.into())))
                            .cursor_pointer()
                            .hover(|s| s.border_color(if is_cur { t.accent } else { t.text_dim }))
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_click(model_listener(model, move |this, _, _, cx| {
                                let catalog = this.catalog();
                                if !filmstrip_uri_is_current(
                                    strip_generation,
                                    catalog.dir_generation(),
                                    catalog.photos_from(0),
                                    &u_open,
                                ) {
                                    return;
                                }
                                let selected = this
                                    .playback()
                                    .pending_uri()
                                    .cloned()
                                    .or_else(|| this.playback_view().current_media_uri());
                                if this.photo_open_failed() || selected.as_ref() != Some(&u_open) {
                                    this.open_media_uri(&u_open, None, cx);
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

#[cfg(test)]
mod filmstrip_tests {
    use super::{
        Annotations, MediaUri, UiLocale, filmstrip_file_label, filmstrip_position,
        filmstrip_thumb_id, filmstrip_uri_is_current,
    };
    use iris_core::store::ColorLabel;
    use std::path::PathBuf;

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

    #[test]
    fn filmstrip_click_requires_current_generation_and_snapshot_membership() {
        let a = MediaUri::Local(PathBuf::from("/photos/a.jpg"));
        let b = MediaUri::Local(PathBuf::from("/photos/b.jpg"));
        let current = vec![a.clone(), b];
        assert!(filmstrip_uri_is_current(7, 7, &current, &a));
        assert!(!filmstrip_uri_is_current(7, 8, &current, &a));
        let old = MediaUri::Local(PathBuf::from("/photos/old.jpg"));
        assert!(!filmstrip_uri_is_current(7, 7, &current, &old));
    }

    #[test]
    fn filmstrip_thumb_identity_follows_path_when_window_recenters() {
        let a = MediaUri::Local(PathBuf::from("/photos/a.jpg"));
        let b = MediaUri::Local(PathBuf::from("/photos/b.jpg"));
        assert_eq!(filmstrip_thumb_id(&a), filmstrip_thumb_id(&a));
        assert_ne!(filmstrip_thumb_id(&a), filmstrip_thumb_id(&b));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn illustrated_home_needs_room_for_both_columns() {
        assert_eq!(home_split(1120., 656., 1.), Some((627., 84.)));
        assert_eq!(home_split(719., 656., 1.), None);
        assert_eq!(home_split(1120., 439., 1.), None);
        // Larger interface text needs a larger window.
        assert_eq!(home_split(800., 656., 1.25), None);
        for width in (720..=2560).step_by(40) {
            for height in (440..=1440).step_by(40) {
                let (side, inset) = home_split(width as f32, height as f32, 1.).unwrap();
                assert!(side <= height as f32);
                let text = HOME_TEXT_W.min(width as f32 - inset - side * 0.86);
                assert!(text >= 300., "{width}x{height}: {text}");
            }
        }
    }

    #[test]
    fn remote_failure_does_not_suggest_a_moved_local_file_or_echo_the_url() {
        let uri = MediaUri::HttpUrl("https://example.org/play?token=private".into());
        for loc in [UiLocale::En, UiLocale::ZhHans] {
            let remote = media_error_text(loc, Some(&uri));
            assert_ne!(
                remote,
                media_error_text(loc, Some(&MediaUri::Local("a.mp4".into())))
            );
            assert!(!remote.0.contains("private") && !remote.1.contains("private"));
        }
    }
}
