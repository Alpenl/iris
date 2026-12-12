//! Media details & playback stats inspector overlay (`I` / `⌘I`).

use gpui::prelude::FluentBuilder;
use gpui::{
    App, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, canvas, div, px,
};
use iris_core::library::{Kind, format_size};
use iris_core::locale::UiLocale;
use iris_core::settings::Side;

use super::WindowShell;
use super::kit::{ellipsis_text, icon_button, panel_header, tip};
use super::views::model_listener;
use crate::assets::Icon;
use crate::theme::{FLOAT_GAP, ThemeFonts, ThemeTokens};

const MAX_PANEL_WIDTH: f32 = 330.;

fn panel_on_left(side: Side, fullscreen: bool) -> bool {
    (side == Side::Left) != fullscreen
}

/// Space occupied by the inspector and any docked sidebar, in window coordinates.
/// In a very narrow window leave feedback below the header instead of clipping it.
pub(super) fn feedback_insets(m: &WindowShell, fullscreen: bool) -> Option<(f32, f32)> {
    let width = m.chrome.last_viewport_w;
    let sidebar = if m.docked_sidebar_open() {
        m.effective_sidebar_width_for(width, false)
    } else {
        0.
    };
    let margin = if fullscreen { FLOAT_GAP } else { 12. };
    let inset = sidebar + MAX_PANEL_WIDTH + 2. * margin;
    if width - inset < 192. {
        return None;
    }
    Some(if panel_on_left(m.settings().directory_side, fullscreen) {
        (inset, 12.)
    } else {
        (12., inset)
    })
}

pub(super) fn render_info_overlay(
    model: &Entity<WindowShell>,
    fullscreen: bool,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let mono_font = ThemeFonts::of(cx).mono;
    let stats = m.playback().cached_stats().cloned().unwrap_or_default();
    let kind = m.playback_view().kind();
    let video_color = stats.video_color_summary_text();
    let video_hdr = kind == Some(Kind::Video) && stats.is_video_hdr();
    let mut rows: Vec<(&'static str, String)> = Vec::new();

    if !stats.file_name.is_empty() {
        rows.push((loc.pick("文件", "File"), stats.file_name));
    }
    if stats.file_size > 0 {
        rows.push((loc.pick("大小", "Size"), format_size(stats.file_size)));
    }
    if !stats.file_format.is_empty() {
        rows.push((loc.pick("容器", "Container"), stats.file_format));
    }
    let (w, h) = stats
        .resolution
        .filter(|&(w, h)| w > 0 && h > 0)
        .unwrap_or_else(|| m.playback_view().display_size());
    if w > 0 && h > 0 && kind != Some(Kind::Audio) {
        rows.push((loc.pick("分辨率", "Resolution"), format!("{w} × {h}")));
    }
    match kind {
        Some(Kind::Video) => {
            if !stats.video_codec.is_empty() {
                rows.push((loc.pick("视频编码", "Video Codec"), stats.video_codec));
            }
            if !stats.pixel_format.is_empty() {
                rows.push((loc.pick("像素格式", "Pixel Format"), stats.pixel_format));
            }
            if let Some(color) = video_color {
                rows.push((loc.pick("色彩 / 动态范围", "Color / HDR"), color));
            }
            if let Some(fps) = stats.video_fps.filter(|v| *v > 0.) {
                rows.push((loc.pick("帧率", "Frame Rate"), format!("{fps:.2} fps")));
            }
            if let Some(br) = stats.video_bitrate.filter(|v| *v > 0.) {
                rows.push((
                    loc.pick("视频码率", "Video Bitrate"),
                    format!("{:.2} Mbps", br / 1_000_000.),
                ));
            }
            rows.push((
                loc.pick("解码器", "Decoder"),
                if stats.hwdec.is_empty() || stats.hwdec == "no" {
                    loc.pick("软件解码", "Software").into()
                } else {
                    match loc {
                        UiLocale::ZhHans => format!("硬件解码 ({})", stats.hwdec),
                        UiLocale::En => format!("Hardware ({})", stats.hwdec),
                    }
                },
            ));
            if let Some(drops) = stats.dropped_frames {
                rows.push((loc.pick("丢帧", "Dropped Frames"), drops.to_string()));
            }
            if !stats.audio_codec.is_empty() {
                let mut audio = stats.audio_codec.to_ascii_uppercase();
                if !stats.audio_channels.is_empty() {
                    audio.push_str(&format!(" · {}", stats.audio_channels));
                }
                if let Some(sr) = stats.audio_sample_rate.filter(|v| *v > 0) {
                    audio.push_str(&format!(" · {:.1} kHz", sr as f64 / 1000.));
                }
                rows.push((loc.pick("音频", "Audio"), audio));
            }
            let chapters = m.playback_view().state().chapters.len();
            if chapters > 0 {
                let ch_val = match loc {
                    UiLocale::ZhHans => format!("{chapters} 个"),
                    UiLocale::En => chapters.to_string(),
                };
                rows.push((loc.pick("章节", "Chapters"), ch_val));
            }
        }
        Some(Kind::Audio) => {
            if !stats.audio_codec.is_empty() {
                rows.push((
                    loc.pick("音频编码", "Audio Codec"),
                    stats.audio_codec.to_ascii_uppercase(),
                ));
            }
            if !stats.audio_channels.is_empty() {
                rows.push((loc.pick("声道", "Channels"), stats.audio_channels));
            }
            if let Some(sr) = stats.audio_sample_rate.filter(|v| *v > 0) {
                rows.push((
                    loc.pick("采样率", "Sample Rate"),
                    format!("{:.1} kHz", sr as f64 / 1000.),
                ));
            }
            if let Some(br) = stats.audio_bitrate.filter(|v| *v > 0.) {
                rows.push((
                    loc.pick("码率", "Bitrate"),
                    format!("{:.0} kbps", br / 1000.),
                ));
            }
        }
        Some(Kind::Photo) => {
            rows.push((
                loc.pick("色彩空间", "Color Space"),
                stats
                    .photo_colour
                    .unwrap_or_else(|| loc.pick("sRGB (默认)", "sRGB (Default)"))
                    .into(),
            ));
            if let Some(exif) = stats.photo_exif {
                if let Some(cam) = exif.camera {
                    rows.push((loc.pick("相机", "Camera"), cam));
                }
                if let Some(lens) = exif.lens {
                    rows.push((loc.pick("镜头", "Lens"), lens));
                }
                let mut shot = Vec::new();
                if let Some(fl) = exif.focal_length {
                    shot.push(fl);
                }
                if let Some(ap) = exif.aperture {
                    shot.push(ap);
                }
                if let Some(ex) = exif.exposure {
                    shot.push(ex);
                }
                if let Some(iso) = exif.iso {
                    shot.push(format!("ISO {iso}"));
                }
                if !shot.is_empty() {
                    rows.push((loc.pick("曝光参数", "Exposure"), shot.join(" · ")));
                }
                if let Some(date) = exif.date_taken {
                    rows.push((loc.pick("拍摄时间", "Date Taken"), date));
                }
            }
        }
        None => {}
    }

    let vp = window.viewport_size();
    let pres = m.shell_presentation();
    let side_margin = if fullscreen { FLOAT_GAP } else { 12. };
    let sidebar_w = if m.docked_sidebar_open() {
        m.effective_sidebar_width_for(f32::from(vp.width), false)
    } else {
        0.
    };
    let video_w = (f32::from(vp.width) - sidebar_w).max(0.);
    let docked_tb_h = if pres.docked_titlebar {
        f32::from(t.titlebar_h)
    } else {
        0.
    };
    let dock_h = m.effective_dock_height(t);
    let docked_dock_h = if !fullscreen && pres.dock_visible && !pres.dock_floating {
        dock_h
    } else {
        0.
    };
    let video_h = (f32::from(vp.height) - docked_tb_h - docked_dock_h).max(0.);
    let mut bottom_reserve = if pres.dock_floating {
        dock_h + pres.floating_dock.margin_bottom
    } else {
        0.
    };
    if m.photo_filmstrip_visible() {
        bottom_reserve += 52.;
    }
    // Reserve the whole reveal region even before hover, so the close button stays put.
    let top = if fullscreen {
        FLOAT_GAP + (f32::from(t.control_h_md) + 8.).max(36.)
    } else if pres.windowed_titlebar_hidden || pres.overlay_titlebar_enabled {
        f32::from(t.titlebar_h) + 12.
    } else {
        12.
    };
    let panel_w = (video_w - side_margin * 2.)
        .clamp(140., MAX_PANEL_WIDTH)
        .min(video_w);
    let upper_h = (video_h - top - 4.).max(80.);
    let max_h = (video_h - top - bottom_reserve - 12.).clamp(80., upper_h);
    let info_slot = m.chrome.probes.info_bounds.clone();
    let close_btn = icon_button("info-close", Icon::Close, false, t)
        .tooltip(tip(
            loc.pick("关闭详情", "Close Info"),
            m.key_hint("toggle_info"),
        ))
        .on_click(model_listener(model, |this, _, _, cx| {
            this.overlays.info_open = false;
            this.wake_cursor(cx);
            this.notify_ui(cx);
        }))
        .into_any_element();
    let place_left = panel_on_left(m.settings().directory_side, fullscreen);
    let panel_box = div()
        .id("media-info")
        .absolute()
        .top(px(top))
        .w(px(panel_w))
        .max_w(px(panel_w))
        .max_h(px(max_h))
        .flex()
        .flex_col()
        .rounded(t.radius_lg)
        .overflow_hidden()
        .bg(t.overlay)
        .border_1()
        .border_color(t.line_strong)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
        .child(panel_header(
            super::strings::chrome::media_info_label(loc),
            video_hdr.then(|| SharedString::from("HDR")),
            Some(close_btn),
            t,
            cx,
        ))
        .child(
            div()
                .id("media-info-scroll")
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .child(
                    div()
                        .w_full()
                        .flex_none()
                        .p(px(10.))
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .children(rows.into_iter().map(|(k, v)| {
                            div()
                                .w_full()
                                .flex()
                                .items_baseline()
                                .justify_between()
                                .gap(px(12.))
                                .text_size(t.text_sm)
                                .child(
                                    div()
                                        .flex_none()
                                        .whitespace_nowrap()
                                        .text_color(t.text_dim)
                                        .child(k),
                                )
                                .child(
                                    ellipsis_text(v)
                                        .flex_1()
                                        .text_right()
                                        .font_family(mono_font.clone())
                                        .text_color(t.text),
                                )
                        })),
                )
                .when_some(
                    super::plugin_runtime::annotations::render_personal_annotations(model, t, cx),
                    |view, annotations| view.child(annotations),
                ),
        )
        .child(
            canvas(move |b, _, _| info_slot.set(Some(b)), |_, _, _, _| {})
                .absolute()
                .inset_0()
                .size_full(),
        );

    if place_left {
        panel_box.left(px(side_margin))
    } else {
        panel_box.right(px(side_margin))
    }
}
