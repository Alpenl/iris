//! The whole player area while a document panel is expanded: the media column beside the
//! note, with the details card over the note. The panel side owns the state and the note.
use gpui::{AnyElement, App, Context, Entity, Window, div, prelude::*, px};

use super::{
    WindowShell, info,
    kit::{Button, IconSize, ellipsis_text, hstack, icon, vstack},
    plugin_ui::panels::{self, page::Column},
    viewport,
    views::model_listener,
};
use crate::{assets::Icon, theme::ThemeTokens};

const COLUMN_W: f32 = 260.;
const NARROW_W: f32 = 720.;
const NARROW_PICTURE: (f32, f32) = (284., 160.);
const PAD: f32 = 14.;
const CAPTION_LINE: f32 = 21.;

/// The page with its media column, or `None` when no panel is expanded.
pub(in crate::ui) fn render(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &mut Context<super::IrisWindow>,
) -> Option<AnyElement> {
    if !model.read(cx).page_open() {
        return None;
    }
    let t = ThemeTokens::of(cx);
    let win_w = f32::from(window.viewport_size().width);
    let narrow = win_w < NARROW_W;
    let column = model.read(cx).page_column();
    // Built first because the viewport needs the mutable context.
    let picture = column.is_some_and(|c| c.picture).then(|| {
        let (w, h) = if narrow {
            NARROW_PICTURE
        } else {
            (COLUMN_W - 1., ((COLUMN_W - 1.) * 9. / 16.).round())
        };
        div()
            .flex()
            .flex_none()
            .w(px(w))
            .h(px(h))
            .child(viewport::render_viewport(model, window, cx))
    });
    let has_picture = picture.is_some();
    let media = column.map(|column| media_column(model, column, picture, narrow, t, cx));
    let page_w = if narrow || media.is_none() {
        win_w
    } else {
        win_w - COLUMN_W
    };
    let shell = model.read(cx);
    let media_ready = shell.playback_view().kind().is_some()
        && !(shell.photo_open_failed() && !shell.media_load_pending());
    let info = (shell.overlays.info_open && media_ready)
        .then(|| info::render_info_overlay(model, false, window, cx).into_any_element());
    let stats = (shell.overlays.stats_hud_open && media_ready)
        .then(|| info::render_stats_hud_overlay(model, false, window, cx))
        .flatten()
        .map(IntoElement::into_any_element);
    Some(
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .when(narrow, |d| d.flex_col())
            // The picture normally carries the player's keyboard focus. Without it the page
            // has to, or Space, arrows and F stop working.
            .when(!has_picture, |d| {
                d.key_context(shell.surface_key_context(window))
                    .track_focus(&shell.focus)
            })
            .children(media)
            .children(panels::page::note(model, page_w, window, t, cx))
            .children(stats)
            .children(info)
            .into_any_element(),
    )
}

/// The video lies below the GPUI layer: no ancestor of the picture may paint a background,
/// only its neighbours.
fn media_column(
    model: &Entity<WindowShell>,
    column: Column,
    picture: Option<gpui::Div>,
    narrow: bool,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let shell = model.read(cx);
    let view = shell.playback_view();
    let has_picture = picture.is_some();
    let name = column.name.then(|| {
        let name = view
            .current()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .or_else(|| view.current_title().map(str::to_owned))
            .unwrap_or_default();
        hstack(8.)
            .px(px(PAD))
            .pt(px(12.))
            .text_size(t.text_sm)
            .text_color(t.text_muted)
            .child(icon(Icon::Audio, IconSize::Sm, t.text_dim, t))
            .child(ellipsis_text(name).flex_1())
    });
    // Two fixed lines, so the next subtitle never moves what is below it.
    let caption = shell.page_shows_caption().then(|| {
        div()
            .mx(px(PAD))
            .mt(px(8.))
            .min_h(px(CAPTION_LINE * 2.))
            .text_size(t.text_md)
            .line_height(px(CAPTION_LINE))
            .child(
                view.current_sub_text()
                    .unwrap_or_default()
                    .trim()
                    .to_owned(),
            )
    });
    let toggle = column.toggle.then(|| {
        Button::ghost("page-picture", t)
            .h(t.control_h_sm)
            .mx(px(6.))
            .px(px(8.))
            .text_size(t.text_sm)
            .text_color(t.text_muted)
            .child(if has_picture {
                "收起画面"
            } else {
                "显示画面"
            })
            .on_click(model_listener(model, |s, _, _, cx| {
                s.toggle_page_picture(cx)
            }))
    });
    let text = vstack(4.)
        .flex_1()
        .min_w_0()
        .items_start()
        .bg(t.window_bg)
        .pb(px(6.))
        .children(name.map(|d| d.w_full()))
        .children(caption)
        .children(toggle);
    if narrow {
        return div()
            .flex()
            .flex_none()
            .border_b_1()
            .border_color(t.line)
            .children(picture)
            .child(text)
            .into_any_element();
    }
    vstack(0.)
        .w(px(COLUMN_W))
        .h_full()
        .flex_none()
        .border_r_1()
        .border_color(t.line)
        .children(picture)
        .child(text.flex_none().border_b_1().border_color(t.line))
        .child(div().flex_1().bg(t.window_bg))
        .into_any_element()
}
