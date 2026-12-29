//! Media details card (`I` / `⌘I`) and transparent on-screen Stats HUD (`Shift+I` / `⇧I`).

use crate::ui::strings::feedback;
use gpui::prelude::FluentBuilder;
use gpui::{
    App, CursorStyle, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, canvas, div, px, rgba,
};
use iris_core::library::{Kind, format_size};
use iris_core::locale::UiLocale;
use iris_core::photo::ExifSummary;
use iris_core::player::{MediaStats, PhotoFormat, format_photo_label};
use iris_core::settings::{OsdAnchor, Side};

use super::kit::{Button, ellipsis_text, hstack, panel_header, tip, vstack};
use super::kit::{
    form::{chip_button, toggle},
    list_row::with_hover_actions,
    stable_element_id, text_label,
};
use super::plugin_runtime::annotations::{
    COLOR_LABELS, color_label_opt_name, label_swatch, photo_button,
};
use super::views::model_listener;
use super::{WindowShell, state::BuiltinDialog};
use crate::assets::Icon;
use crate::platform::prompt_for_save_path;
use crate::theme::{FLOAT_GAP, ThemeFonts, ThemeTokens};
use iris_core::player::format_time;
use iris_core::store::{AnnotationEdit, ColorLabel, TimeMarker};

/// Details card over an expanded panel.
const PAGE_CARD_W: f32 = 300.;
const PAGE_MARGIN: f32 = 16.;
const PAGE_GAP: f32 = 12.;
const MAX_PANEL_WIDTH: f32 = 330.;
const MAX_STATS_HUD_WIDTH: f32 = 460.;
const STATS_HUD_SCRIM: u32 = 0x090A0D6E;
const STATS_HUD_LABEL: u32 = 0xC9D1D9CC;
const STATS_HUD_VALUE: u32 = 0xF5F7FAFF;

fn photo_format(
    loc: UiLocale,
    file_format: &str,
    codec: &str,
) -> Option<(&'static str, &'static str)> {
    match format_photo_label(file_format, codec)? {
        PhotoFormat::Container(name) => Some((loc.pick("格式", "Format"), name)),
        PhotoFormat::Codec(encoding) => Some((loc.pick("图像编码", "Image Codec"), encoding)),
    }
}

fn format_video_bitrate(bps: f64) -> String {
    if bps >= 1_000_000. {
        format!("{:.2} Mbps", bps / 1_000_000.)
    } else {
        format!("{:.0} kbps", bps / 1_000.)
    }
}

fn format_dropped_frames(
    loc: UiLocale,
    vo_drops: Option<i64>,
    decoder_drops: Option<i64>,
) -> Option<String> {
    if vo_drops.is_none() && decoder_drops.is_none() {
        return None;
    }
    let vo = vo_drops.unwrap_or(0).max(0);
    let dec = decoder_drops.unwrap_or(0).max(0);
    Some(match loc {
        UiLocale::ZhHans => format!("VO {vo} / 解码 {dec}"),
        UiLocale::En => format!("VO {vo} / Decoder {dec}"),
    })
}

fn reduced_photo_preview((w, h): (i64, i64), (pw, ph): (i64, i64)) -> bool {
    w > 0 && h > 0 && pw > 0 && ph > 0 && pw.max(ph) < w.max(h)
}

fn photo_resolution(w: i64, h: i64) -> String {
    let mp = w as f64 * h as f64 / 1_000_000.;
    if mp >= 1. {
        format!("{w} × {h} · {mp:.1} MP")
    } else {
        format!("{w} × {h}")
    }
}

fn photo_unit(value: String, unit: &str) -> String {
    if let Some(number) = value.strip_suffix(unit)
        && number.ends_with(|c: char| c.is_ascii_digit())
    {
        format!("{number} {unit}")
    } else {
        value
    }
}

// EXIF uses colons for both the date and time. Leave nonstandard timestamps intact.
fn photo_capture_date(date: String) -> String {
    if let Some(prefix) = date.as_bytes().get(..10)
        && prefix.iter().enumerate().all(|(i, b)| match i {
            4 | 7 => *b == b':',
            _ => b.is_ascii_digit(),
        })
    {
        date.replacen(':', "-", 2)
    } else {
        date
    }
}

fn photo_exif_rows(loc: UiLocale, exif: ExifSummary) -> Vec<(&'static str, String)> {
    [
        (
            loc.pick("拍摄时间", "Date Taken"),
            exif.date_taken.map(photo_capture_date),
        ),
        (loc.pick("相机", "Camera"), exif.camera),
        (loc.pick("镜头", "Lens"), exif.lens),
        (
            loc.pick("焦距", "Focal Length"),
            exif.focal_length.map(|value| photo_unit(value, "mm")),
        ),
        (
            loc.pick("35 mm 等效焦距", "35 mm Equiv."),
            exif.focal_length_35mm.map(|value| format!("{value} mm")),
        ),
        (loc.pick("光圈", "Aperture"), exif.aperture),
        (
            loc.pick("快门速度", "Shutter Speed"),
            exif.exposure.map(|value| photo_unit(value, "s")),
        ),
        (
            loc.pick("曝光补偿", "Exposure Bias"),
            exif.exposure_bias.map(|value| format!("{value} EV")),
        ),
        ("ISO", exif.iso.map(|iso| iso.to_string())),
    ]
    .into_iter()
    .filter_map(|(label, value)| value.filter(|v| !v.trim().is_empty()).map(|v| (label, v)))
    .collect()
}

// Local media stats already contain just the basename. A remote title can instead
// be a signed URL or provider path, so never expand it into the photo inspector.
fn show_photo_filename(name: &str, local: bool) -> bool {
    local || !name.contains(['/', '\\', '?', '#'])
}

// Leave room for the longest label and a numeric value after panel padding and border.
fn stack_photo_details(panel_w: f32, font_size: f32) -> bool {
    panel_w - 22. < 18. * font_size
}

fn panel_on_left(side: Side) -> bool {
    side == Side::Left
}

/// Resolved anchor and optional horizontal insets `(left, right)` for top OSD/Toast pills
/// so centered feedback (`+5s`, volume, etc.) stays truly centered across the viewport
/// unless the Media Info card physically overlaps the pill zone (#319).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct FeedbackPlacement {
    pub(super) anchor: OsdAnchor,
    pub(super) insets: Option<(f32, f32)>,
}

fn resolve_feedback_placement(
    preferred: OsdAnchor,
    window_w: f32,
    pill_top: f32,
    pill_h: f32,
    info_rect: Option<(f32, f32, f32, f32)>,
) -> FeedbackPlacement {
    let Some((ix, iy, iw, ih)) = info_rect else {
        return FeedbackPlacement {
            anchor: preferred,
            insets: None,
        };
    };
    let top_band_overlaps = iy < pill_top + pill_h + 6. && iy + ih > pill_top - 6.;
    if !top_band_overlaps {
        return FeedbackPlacement {
            anchor: preferred,
            insets: None,
        };
    }
    const CENTER_HALF_RESERVE: f32 = 152.;
    const CORNER_RESERVE: f32 = 280.;
    const GAP: f32 = 12.;
    const MIN_CLEAR_W: f32 = 192.;
    match preferred {
        OsdAnchor::TopCenter => {
            let center_l = window_w * 0.5 - CENTER_HALF_RESERVE;
            let center_r = window_w * 0.5 + CENTER_HALF_RESERVE;
            if ix + iw > center_l && ix < center_r {
                FeedbackPlacement {
                    anchor: OsdAnchor::BottomCenter,
                    insets: None,
                }
            } else {
                FeedbackPlacement {
                    anchor: OsdAnchor::TopCenter,
                    insets: None,
                }
            }
        }
        OsdAnchor::TopLeft => {
            if ix < 16. + CORNER_RESERVE && ix + iw > 16. {
                let left = (ix + iw + GAP).max(16.);
                if window_w - left - 16. >= MIN_CLEAR_W {
                    FeedbackPlacement {
                        anchor: OsdAnchor::TopLeft,
                        insets: Some((left, 16.)),
                    }
                } else {
                    FeedbackPlacement {
                        anchor: OsdAnchor::BottomCenter,
                        insets: None,
                    }
                }
            } else {
                FeedbackPlacement {
                    anchor: OsdAnchor::TopLeft,
                    insets: None,
                }
            }
        }
        OsdAnchor::TopRight => {
            let corner_l = (window_w - 16. - CORNER_RESERVE).max(16.);
            if ix + iw > corner_l && ix < window_w - 16. {
                let right = (window_w - ix + GAP).max(16.);
                if window_w - 16. - right >= MIN_CLEAR_W {
                    FeedbackPlacement {
                        anchor: OsdAnchor::TopRight,
                        insets: Some((16., right)),
                    }
                } else {
                    FeedbackPlacement {
                        anchor: OsdAnchor::BottomCenter,
                        insets: None,
                    }
                }
            } else {
                FeedbackPlacement {
                    anchor: OsdAnchor::TopRight,
                    insets: None,
                }
            }
        }
        OsdAnchor::BottomCenter => FeedbackPlacement {
            anchor: OsdAnchor::BottomCenter,
            insets: None,
        },
    }
}

pub(super) fn feedback_placement(
    m: &WindowShell,
    fullscreen: bool,
    window: &Window,
    pill_top: f32,
    t: ThemeTokens,
) -> FeedbackPlacement {
    let preferred = m.settings().osd_anchor;
    let inspecting = m.overlays.info_open
        && m.playback_view().current_media_uri().is_some()
        && !m.gallery_open()
        && !(m.photo_open_failed() && !m.media_load_pending());
    let window_w = f32::from(window.viewport_size().width);
    if !inspecting {
        return FeedbackPlacement {
            anchor: preferred,
            insets: None,
        };
    }
    let info_rect = if let Some(b) = m.chrome.probes.info_bounds.get() {
        let w = f32::from(b.size.width);
        let h = f32::from(b.size.height);
        (w > 0. && h > 0.).then_some((f32::from(b.origin.x), f32::from(b.origin.y), w, h))
    } else {
        let geom = compute_info_panel_geometry(m, fullscreen, window, t);
        let pres = m.shell_presentation();
        let top_titlebar = if pres.titlebar == super::chrome::TitlebarState::Docked {
            f32::from(t.titlebar_h)
        } else {
            0.
        };
        let panels = m.panel_insets(
            window_w,
            f32::from(window.viewport_size().height) - top_titlebar,
        );
        Some((
            panels.left + geom.left,
            top_titlebar + panels.top + geom.top,
            geom.panel_w,
            geom.panel_h,
        ))
    };
    resolve_feedback_placement(
        preferred,
        window_w,
        pill_top,
        f32::from(t.control_h_md),
        info_rect,
    )
}

const INFO_PANEL_PAD: f32 = 10.;
const INFO_STACKED_GAP: f32 = 1.;

type Row = (&'static str, String);

#[derive(Default)]
struct MediaSummary {
    resolution: Option<Row>,
    codec: Option<Row>,
    duration: Option<Row>,
    size: Option<Row>,
    bitrate: Option<Row>,
    zoom: Option<Row>,
}

impl MediaSummary {
    fn rows(&self) -> impl Iterator<Item = &Row> {
        [
            &self.resolution,
            &self.codec,
            &self.duration,
            &self.size,
            &self.bitrate,
            &self.zoom,
        ]
        .into_iter()
        .flatten()
    }
}

#[derive(Default)]
struct InfoPanelData {
    name: Option<Row>,
    summary: MediaSummary,
    exif_rows: Vec<Row>,
    picture: Vec<Row>,
    playback: Vec<Row>,
    sound: Vec<Row>,
    file: Vec<Row>,
    is_photo: bool,
}

impl InfoPanelData {
    fn technical(&self) -> impl Iterator<Item = &Row> {
        self.picture
            .iter()
            .chain(&self.playback)
            .chain(&self.sound)
            .chain(&self.file)
    }

    fn rows(&self) -> impl Iterator<Item = &Row> {
        self.name
            .iter()
            .chain(self.summary.rows())
            .chain(&self.exif_rows)
            .chain(self.technical())
    }

    fn report(&self) -> Option<String> {
        self.rows().next()?;
        let mut text = String::from("Iris\n");
        for (key, value) in self.rows() {
            text.push_str(key);
            text.push('\t');
            text.push_str(&value.replace(char::is_control, " "));
            text.push('\n');
        }
        Some(text)
    }
}

impl WindowShell {
    fn info_report(&self) -> Option<String> {
        if self.settings().privacy_mode || !self.overlays.info_open {
            return None;
        }
        collect_info_panel_data(self, self.ui_locale()).report()
    }

    fn save_info_report(&mut self, cx: &mut gpui::Context<Self>) {
        let Some(text) = self.info_report() else {
            return;
        };
        let epoch = self.app.privacy_epoch();
        let dir = self.app.default_playlist_export_dir();
        let rx = prompt_for_save_path(cx, &dir, "Iris.txt");
        cx.spawn(async move |this, cx| {
            let path = match super::await_save_dialog(&dir, rx, || {
                Some(cx.update(|cx| prompt_for_save_path(cx, std::path::Path::new(""), "Iris.txt")))
            })
            .await
            {
                Ok(Some(path)) => path,
                Ok(None) => return,
                Err(_) => {
                    let _ = this.update(cx, |this, cx| {
                        let loc = this.ui_locale();
                        this.show_error_toast(feedback::open_save_dialog_failed(loc), cx);
                    });
                    return;
                }
            };
            if this
                .update(cx, |this, _| {
                    !this.settings().privacy_mode && this.app.privacy_epoch() == epoch
                })
                .ok()
                != Some(true)
            {
                return;
            }
            // Write only the exact path confirmed by the native dialog.
            if !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"))
            {
                let _ = this.update(cx, |this, cx| {
                    this.show_error_toast(feedback::text_extension(this.ui_locale()), cx);
                });
                return;
            }
            let result = cx
                .background_executor()
                .spawn(async move { iris_core::fs_util::atomic_write(&path, text.as_bytes()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let loc = this.ui_locale();
                match result {
                    Ok(()) => this.show_toast(feedback::media_info_saved(loc), cx),
                    Err(_) => this.show_error_toast(feedback::media_info_save_failed(loc), cx),
                }
            });
        })
        .detach();
    }
}

fn build_media_info_rows(
    stats: Option<&MediaStats>,
    kind: Option<Kind>,
    resolution: (i64, i64),
    chapters: usize,
    is_local: bool,
    loc: UiLocale,
    duration: f64,
) -> InfoPanelData {
    let mut data = InfoPanelData {
        is_photo: kind == Some(Kind::Photo),
        ..Default::default()
    };
    let (w, h) = resolution;
    if w > 0 && h > 0 && kind != Some(Kind::Audio) {
        data.summary.resolution = Some((loc.pick("分辨率", "Resolution"), format!("{w} × {h}")));
        if data.is_photo && w as f64 * h as f64 >= 1_000_000. {
            data.picture
                .push((loc.pick("像素数", "Pixels"), photo_resolution(w, h)));
        }
    }
    if !data.is_photo && duration.is_finite() && duration > 0. {
        data.summary.duration = Some((loc.pick("时长", "Duration"), format_time(duration)));
    }
    let Some(stats) = stats else { return data };
    if !stats.file_name.is_empty() && show_photo_filename(&stats.file_name, is_local) {
        data.name = Some((loc.pick("文件", "File"), stats.file_name.clone()));
    }
    if data.is_photo {
        if let Some((label, format)) = photo_format(loc, &stats.file_format, &stats.video_codec) {
            data.summary.codec = Some((label, format.into()));
        }
    } else {
        if let Some(container) = stats.container_label() {
            data.file.push((loc.pick("容器", "Container"), container));
        }
        let codec = match kind {
            Some(Kind::Video) => stats.video_codec_label(),
            Some(Kind::Audio) => stats.audio_codec_label(),
            _ => None,
        };
        if let Some(codec) = codec {
            data.summary.codec = Some((loc.pick("编码", "Codec"), codec));
        }
    }
    if stats.file_size > 0 {
        data.summary.size = Some((loc.pick("大小", "Size"), format_size(stats.file_size)));
    }
    match kind {
        Some(Kind::Video) => append_video_info_rows(
            &mut data,
            stats,
            chapters,
            stats.video_color_summary_text(),
            loc,
        ),
        Some(Kind::Audio) => {
            if let Some(br) = stats.audio_bitrate.filter(|v| v.is_finite() && *v > 0.) {
                data.summary.bitrate = Some((
                    loc.pick("码率", "Bitrate"),
                    format!("{:.0} kbps", br / 1000.),
                ));
            }
            append_audio_info_rows(&mut data.sound, stats, loc);
        }
        Some(Kind::Photo) | None => {}
    }
    data
}

fn collect_info_panel_data(m: &WindowShell, loc: UiLocale) -> InfoPanelData {
    let cached = m.playback().cached_stats();
    let kind = m.playback_view().kind();
    let is_photo = kind == Some(Kind::Photo);
    let photo_size = is_photo
        .then(|| m.playback_view().display_size())
        .filter(|&(w, h)| w > 0 && h > 0);
    let (w, h) = photo_size
        .or_else(|| {
            cached
                .and_then(|s| s.resolution)
                .filter(|&(w, h)| w > 0 && h > 0)
        })
        .unwrap_or_else(|| m.playback_view().display_size());
    let chapters = m.playback_view().state().chapters.len();
    let is_local = m.playback_view().current().is_some()
        || m.playback_view()
            .current_media_uri()
            .is_some_and(|u| u.is_archive());
    let mut data = build_media_info_rows(
        cached,
        kind,
        (w, h),
        chapters,
        is_local,
        loc,
        m.playback_view().state().duration,
    );

    if data.name.is_none()
        && is_local
        && let Some(uri) = m.playback_view().current_media_uri()
        && (uri.is_archive() || uri.as_local_path().is_some())
    {
        data.name = Some((loc.pick("文件", "File"), uri.display_name()));
    }
    if is_photo {
        if m.image_geometry_ready() {
            data.summary.zoom = Some((
                loc.pick("缩放", "Zoom"),
                m.photo_zoom_control_label(m.photo_backing_scale()),
            ));
        }
        if reduced_photo_preview(
            (w, h),
            m.photos
                .output_size()
                .unwrap_or(m.playback_view().state().video_size),
        ) {
            data.picture.push((
                loc.pick("显示", "Display"),
                loc.pick(
                    "缩小预览 · 按原图尺寸缩放",
                    "Reduced preview · Zoom uses original dimensions",
                )
                .into(),
            ));
        }
        if let Some(stats) = cached {
            data.picture.push((
                loc.pick("色彩空间", "Color Space"),
                stats
                    .photo_colour
                    .unwrap_or_else(|| loc.pick("sRGB (默认)", "sRGB (Default)"))
                    .into(),
            ));
            if let Some(exif) = stats.photo_exif.clone() {
                data.exif_rows = photo_exif_rows(loc, exif);
            }
        }
    }

    data
}

fn append_video_info_rows(
    data: &mut InfoPanelData,
    stats: &MediaStats,
    chapters: usize,
    video_color: Option<String>,
    loc: UiLocale,
) {
    let rows = &mut data.picture;
    if !stats.pixel_format.is_empty() {
        rows.push((
            loc.pick("像素格式", "Pixel Format"),
            stats.pixel_format.clone(),
        ));
    }
    if let Some(color) = video_color {
        rows.push((loc.pick("色彩 / 动态范围", "Color / HDR"), color));
    }
    if let Some(fps) = stats.video_fps.filter(|v| v.is_finite() && *v > 0.) {
        rows.push((loc.pick("帧率", "Frame Rate"), format!("{fps:.2} fps")));
    }
    if let Some(br) = stats
        .video_stream_bitrate
        .filter(|v| v.is_finite() && *v > 0.)
    {
        rows.push((
            loc.pick("视频码率", "Video Bitrate"),
            format_video_bitrate(br),
        ));
    }
    if let Some(br) = stats.video_bitrate.filter(|v| v.is_finite() && *v > 0.) {
        rows.push((
            loc.pick("实时码率", "Live Bitrate"),
            format_video_bitrate(br),
        ));
    }
    let rows = &mut data.playback;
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
    if let Some(drops) =
        format_dropped_frames(loc, stats.dropped_frames, stats.decoder_dropped_frames)
    {
        rows.push((loc.pick("丢帧", "Dropped Frames"), drops));
    }
    if let Some(mut audio) = stats.audio_codec_label() {
        if !stats.audio_channels.is_empty() {
            audio.push_str(&format!(" · {}", stats.audio_channels));
        }
        if let Some(sr) = stats.audio_sample_rate.filter(|v| *v > 0) {
            audio.push_str(&format!(" · {:.1} kHz", sr as f64 / 1000.));
        }
        data.sound.push((loc.pick("音频", "Audio"), audio));
    }
    if chapters > 0 {
        let ch_val = match loc {
            UiLocale::ZhHans => format!("{chapters} 个"),
            UiLocale::En => chapters.to_string(),
        };
        data.file.push((loc.pick("章节", "Chapters"), ch_val));
    }
}

fn append_audio_info_rows(
    rows: &mut Vec<(&'static str, String)>,
    stats: &MediaStats,
    loc: UiLocale,
) {
    if !stats.audio_channels.is_empty() {
        rows.push((loc.pick("声道", "Channels"), stats.audio_channels.clone()));
    }
    if let Some(sr) = stats.audio_sample_rate.filter(|v| *v > 0) {
        rows.push((
            loc.pick("采样率", "Sample Rate"),
            format!("{:.1} kHz", sr as f64 / 1000.),
        ));
    }
}

struct InfoPanelGeometry {
    side_margin: f32,
    default_top: f32,
    left: f32,
    top: f32,
    /// Anchor to the bottom instead of `top`, so the card grows upward.
    bottom: Option<f32>,
    panel_w: f32,
    panel_h: f32,
    hud_max_w: f32,
    max_h: f32,
}

fn clamp_info_panel_position(
    raw: (f32, f32),
    video_w: f32,
    video_h: f32,
    panel_w: f32,
    panel_h: f32,
    min_top: f32,
    margin: f32,
) -> (f32, f32) {
    let max_x = (video_w - panel_w - margin).max(0.);
    let min_x = margin.min(max_x);
    let x = raw.0.clamp(min_x, max_x);
    let clamped_h = panel_h.clamp(48., (video_h - min_top - margin).max(48.));
    let max_y = (video_h - clamped_h - margin).max(min_top);
    let y = raw.1.clamp(min_top, max_y);
    (x, y)
}

struct InfoPanelViewportMetrics {
    side_margin: f32,
    video_w: f32,
    video_h: f32,
    panel_w: f32,
    hud_max_w: f32,
    measured_h: f32,
    drag_min_top: f32,
    default_top: f32,
    bottom_reserve: f32,
}

fn info_panel_viewport_metrics(
    m: &WindowShell,
    fullscreen: bool,
    window: &Window,
    t: ThemeTokens,
) -> InfoPanelViewportMetrics {
    let vp = window.viewport_size();
    let pres = m.shell_presentation();
    let side_margin = if fullscreen {
        FLOAT_GAP
    } else {
        crate::theme::SPACE_MD
    };
    let window_w = f32::from(vp.width);
    let video_w = if m.page_open() {
        super::chrome::geometry::note_width(window_w, m.page_column().is_some())
    } else {
        (window_w - m.docked_sidebar_width(window_w)).max(0.)
    };
    let docked_tb_h = if pres.titlebar == super::chrome::TitlebarState::Docked {
        f32::from(t.titlebar_h)
    } else {
        0.
    };
    let dock_h = m.effective_dock_height(t);
    let docked_dock_h = if pres.dock == super::chrome::DockState::Docked {
        dock_h
    } else {
        0.
    };
    let panels = m.panel_insets(vp.width.into(), f32::from(vp.height) - docked_tb_h);
    let video_h =
        (f32::from(vp.height) - docked_tb_h - docked_dock_h - panels.top - panels.bottom).max(0.);
    let mut bottom_reserve = if pres.dock == super::chrome::DockState::Overlay {
        dock_h + pres.floating_dock.margin_bottom
    } else {
        0.
    };
    if m.photo_filmstrip_visible() {
        bottom_reserve += 52.;
    }
    let default_top = pres.inspector_top(fullscreen, &t);
    let avail_w = (video_w - side_margin * 2.).max(0.);
    let max_w = if m.page_open() {
        PAGE_CARD_W
    } else {
        MAX_PANEL_WIDTH
    };
    let panel_w = avail_w.clamp(140., max_w).min(video_w);
    let hud_max_w = avail_w.clamp(160., MAX_STATS_HUD_WIDTH).min(video_w);
    let measured_h = m
        .chrome
        .probes
        .info_bounds
        .get()
        .map(|b| f32::from(b.size.height))
        .filter(|h| h.is_finite() && *h > 0.)
        .unwrap_or(260.);
    let drag_min_top = if pres.titlebar == super::chrome::TitlebarState::OverlayHover {
        f32::from(t.titlebar_h) + 4.
    } else {
        side_margin
    };
    InfoPanelViewportMetrics {
        side_margin,
        video_w,
        video_h,
        panel_w,
        hud_max_w,
        measured_h,
        drag_min_top,
        default_top,
        bottom_reserve,
    }
}

fn compute_info_panel_geometry(
    m: &WindowShell,
    fullscreen: bool,
    window: &Window,
    t: ThemeTokens,
) -> InfoPanelGeometry {
    let vp = info_panel_viewport_metrics(m, fullscreen, window, t);
    if m.page_open() && m.overlays.info_pos.is_none() {
        // Keep the card in the lower corner of the editor while watching a video.
        let max_h = (vp.video_h - vp.side_margin - PAGE_GAP).max(80.);
        let panel_h = vp.measured_h.min(max_h);
        return InfoPanelGeometry {
            side_margin: vp.side_margin,
            default_top: vp.default_top,
            left: (vp.video_w - PAGE_MARGIN - vp.panel_w).max(0.),
            top: (vp.video_h - PAGE_GAP - panel_h).max(0.),
            bottom: Some(PAGE_GAP),
            panel_w: vp.panel_w,
            panel_h,
            hud_max_w: vp.hud_max_w,
            max_h,
        };
    }
    let default_left = if panel_on_left(m.settings().directory_side) {
        vp.side_margin.min((vp.video_w - vp.panel_w).max(0.))
    } else {
        (vp.video_w - vp.side_margin - vp.panel_w).max(0.)
    };
    let (left, top) = match m.overlays.info_pos {
        Some(pos) => clamp_info_panel_position(
            pos,
            vp.video_w,
            vp.video_h,
            vp.panel_w,
            vp.measured_h,
            vp.drag_min_top,
            vp.side_margin,
        ),
        None => (default_left, vp.default_top),
    };
    let upper_h = (vp.video_h - top - 4.).max(80.);
    let reserve = if m.overlays.info_pos.is_some() {
        vp.side_margin
    } else {
        vp.bottom_reserve + 12.
    };
    let max_h = (vp.video_h - top - reserve).clamp(80., upper_h);
    let panel_h = vp.measured_h.min(max_h);
    InfoPanelGeometry {
        side_margin: vp.side_margin,
        default_top: vp.default_top,
        left,
        top,
        bottom: None,
        panel_w: vp.panel_w,
        panel_h,
        hud_max_w: vp.hud_max_w,
        max_h,
    }
}

pub(super) fn clamp_dragged_info_pos(
    m: &WindowShell,
    raw: (f32, f32),
    window: &Window,
    t: ThemeTokens,
) -> (f32, f32) {
    let vp = info_panel_viewport_metrics(m, m.is_fullscreen(), window, t);
    clamp_info_panel_position(
        raw,
        vp.video_w,
        vp.video_h,
        vp.panel_w,
        vp.measured_h,
        vp.drag_min_top,
        vp.side_margin,
    )
}

fn render_info_detail_row(
    (key, value): (&'static str, String),
    is_photo: bool,
    stacked: bool,
    mono_font: SharedString,
    t: ThemeTokens,
) -> gpui::Div {
    let value = if is_photo {
        // Let GPUI wrap long filenames and metadata, including unbroken lens IDs.
        div()
            .min_w_0()
            .overflow_hidden()
            .child(value.replace(['\n', '\r', '\u{2028}', '\u{2029}'], " "))
    } else {
        ellipsis_text(value)
    };
    div()
        .w_full()
        .flex()
        .when(stacked, |d| d.flex_col().gap(px(INFO_STACKED_GAP)))
        .when(!stacked, |d| {
            d.when(is_photo, |d| d.items_start())
                .when(!is_photo, |d| d.items_baseline())
                .justify_between()
                .gap(px(crate::theme::SPACE_MD))
        })
        .text_size(t.text_sm)
        .child(
            div()
                .flex_none()
                .when(!stacked, |d| d.whitespace_nowrap())
                .text_color(t.text_dim)
                .child(key),
        )
        .child(
            value
                .when(stacked, |d| d.w_full())
                .when(!stacked, |d| d.flex_1().text_right())
                .font_family(mono_font)
                .text_color(t.text),
        )
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum InfoMenu {
    #[default]
    Closed,
    Report,
    Markers,
}

#[derive(Clone, Copy, Default)]
struct InfoState {
    menu: InfoMenu,
    technical: bool,
    hide_exif: bool,
}

fn toggle_menu(
    state: &Entity<InfoState>,
    menu: InfoMenu,
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
    let state = state.clone();
    move |_, _, cx| {
        state.update(cx, |s, cx| {
            s.menu = if s.menu == menu {
                InfoMenu::Closed
            } else {
                menu
            };
            cx.notify();
        })
    }
}

pub(super) fn color_button(
    id: impl Into<gpui::ElementId>,
    color: Option<ColorLabel>,
    selected: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> Button {
    let label = color_label_opt_name(loc, color);
    Button::ghost(id, t)
        .min_w(t.control_h_sm)
        .h(t.control_h_sm)
        .aria_label(label)
        .tooltip(tip(label, None))
        .selected(selected)
        .when(selected, |b| b.border_1().border_color(t.text))
        .child(div().size(t.icon_sm).map(|d| match color {
            Some(color) => d.bg(label_swatch(color)),
            None => d.border_1().border_color(t.line_strong),
        }))
}

fn rating_after_click(current: u8, stars: u8) -> u8 {
    if current == stars { 0 } else { stars }
}

fn ordered_markers(value: &iris_core::store::Annotations) -> Vec<&TimeMarker> {
    let mut markers: Vec<_> = value.markers.values().collect();
    markers.sort_by(|a, b| {
        a.position_ms
            .cmp(&b.position_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
    markers
}

fn current_marker(shell: &WindowShell, generation: u64, marker: &TimeMarker) -> bool {
    shell.playback().load_generation() == generation
        && shell
            .app
            .visible_annotation_uri()
            .and_then(|uri| shell.catalog().store().annotations(&uri))
            .and_then(|value| value.markers.get(&marker.id))
            == Some(marker)
}

fn marker_row(
    model: &Entity<WindowShell>,
    generation: u64,
    marker: &TimeMarker,
    loc: UiLocale,
    t: ThemeTokens,
) -> gpui::AnyElement {
    let id = |key| stable_element_id(key, (generation, &marker.id));
    let time = marker.position_ms as f64 / 1000.;
    let seek = marker.clone();
    let edit = marker.clone();
    let remove = marker.clone();
    let row = hstack(6.)
        .id(id("marker"))
        .w_full()
        .min_w_0()
        .h(t.control_h_md)
        .cursor_pointer()
        .hover(|s| s.bg(t.hover))
        .tooltip(tip(marker.label.clone(), None))
        .on_click(model_listener(model, move |this, _, _, cx| {
            if current_marker(this, generation, &seek) {
                let out = this.app.seek_absolute(time);
                this.apply_playback_action(out, cx);
            }
        }))
        .child(
            div()
                .size(px(7.))
                .bg(marker.color.map_or(t.text_faint, label_swatch)),
        )
        .child(text_label(format_time(time), t.text_sm, t.text_dim));
    let actions = hstack(3.)
        .child(
            Button::ghost(id("marker-edit"), t)
                .child(loc.pick("编辑", "Edit"))
                .on_click_in_row(model_listener(model, move |this, _, w, cx| {
                    if current_marker(this, generation, &edit) {
                        this.open_builtin_dialog(
                            BuiltinDialog::EditTimeMarker {
                                id: edit.id.clone(),
                                position_ms: edit.position_ms,
                                label: edit.label.clone(),
                                color: edit.color,
                            },
                            w,
                            cx,
                        );
                    }
                })),
        )
        .child(
            Button::ghost(id("marker-remove"), t)
                .child(text_label(loc.pick("移除", "Remove"), t.text_sm, t.danger))
                .on_click_in_row(model_listener(model, move |this, _, _, cx| {
                    if current_marker(this, generation, &remove) {
                        this.native_annotation(
                            Some(AnnotationEdit::RemoveMarker {
                                id: remove.id.clone(),
                            }),
                            cx,
                        );
                    }
                })),
        );
    with_hover_actions(
        row,
        4.,
        || {
            ellipsis_text(marker.label.clone())
                .text_color(t.text)
                .text_size(t.text_sm)
                .flex_1()
        },
        None,
        actions,
    )
    .into_any_element()
}

fn annotation_controls(
    model: &Entity<WindowShell>,
    state: &Entity<InfoState>,
    t: ThemeTokens,
    cx: &App,
) -> Option<gpui::Div> {
    let m = model.read(cx);
    let uri = m.app.visible_annotation_uri()?;
    let generation = m.playback().load_generation();
    let loc = m.ui_locale();
    let empty = iris_core::store::Annotations::default();
    let value = m.catalog().store().annotations(&uri).unwrap_or(&empty);
    let rating = value.rating;
    let row = || hstack(3.).w_full().flex_wrap();
    let ratings = (1..=5u8).map(|stars| {
        let label = match loc {
            UiLocale::ZhHans => format!("{stars} 星"),
            UiLocale::En => format!("{stars} stars"),
        };
        let glyph = if stars <= rating {
            Icon::StarFill
        } else {
            Icon::Star
        };
        let button = Button::icon(("rating", usize::from(stars)), glyph, t)
            .selected(stars <= rating)
            .accent_when_selected(true)
            .aria_label(label.clone())
            .tooltip(tip(label, None));
        photo_button(m, "rating", usize::from(stars), button).on_click(model_listener(
            model,
            move |this, _, _, cx| {
                if this.playback().load_generation() == generation
                    && let Some(uri) = this.app.visible_annotation_uri()
                {
                    let current = this
                        .catalog()
                        .store()
                        .annotations(&uri)
                        .map_or(0, |v| v.rating);
                    if current == rating {
                        this.native_annotation(
                            Some(AnnotationEdit::Rating {
                                rating: rating_after_click(current, stars),
                            }),
                            cx,
                        );
                    }
                }
            },
        ))
    });
    let colors = COLOR_LABELS.iter().copied().enumerate().map(|(i, color)| {
        photo_button(
            m,
            "label",
            i,
            color_button(("color-label", i), color, value.color == color, loc, t),
        )
        .on_click(model_listener(model, move |this, _, _, cx| {
            if this.playback().load_generation() == generation
                && this.app.visible_annotation_uri().is_some()
            {
                this.native_annotation(Some(AnnotationEdit::Color { color }), cx);
            }
        }))
    });
    let mut panel = vstack(5.)
        .w_full()
        .flex_none()
        .border_t_1()
        .border_color(t.line)
        .p(px(INFO_PANEL_PAD))
        .child(row().children(ratings))
        .child(row().children(colors));
    if m.playback_view().kind() == Some(Kind::Photo) {
        if m.app.can_cull_photos() {
            let rejected = value.rejected;
            let label = if rejected {
                loc.pick("取消淘汰", "Unreject")
            } else {
                loc.pick("淘汰", "Reject")
            };
            panel = panel
                .child(
                    row()
                        .justify_between()
                        .child(text_label(
                            loc.pick("评分后翻到下一张", "Advance after rating"),
                            t.text_sm,
                            t.text,
                        ))
                        .child(photo_button(
                            m,
                            "auto",
                            0,
                            toggle(
                                "photo-auto-advance",
                                m.app.photo_auto_advance(),
                                t,
                                None,
                                model_listener(model, move |this, &enabled, _, cx| {
                                    if this.playback().load_generation() == generation
                                        && this.app.can_cull_photos()
                                    {
                                        this.app.set_photo_auto_advance(enabled);
                                        this.notify_ui(cx);
                                    }
                                }),
                            ),
                        )),
                )
                .child(
                    row()
                        .justify_between()
                        .child(text_label(
                            if rejected {
                                loc.pick("已淘汰", "Rejected")
                            } else {
                                loc.pick("淘汰这张", "Reject this photo")
                            },
                            t.text_sm,
                            t.text,
                        ))
                        .child(
                            photo_button(
                                m,
                                "photo_reject",
                                0,
                                chip_button("photo_reject", label, rejected, t),
                            )
                            .tooltip(m.act_tip(label, "photo_reject"))
                            .on_click(model_listener(
                                model,
                                move |this, _, _, cx| {
                                    if this.playback().load_generation() == generation {
                                        this.toggle_photo_rejection(Some(rejected), cx);
                                    }
                                },
                            )),
                        ),
                );
        }
        return Some(panel);
    }
    let can_copy = !m.settings().privacy_mode
        && (!value.markers.is_empty() || !m.playback_view().state().chapters.is_empty());
    let open = state.read(cx).menu == InfoMenu::Markers && can_copy;
    let markers = ordered_markers(value);
    let copy_label = loc.pick("复制时间标记", "Copy markers");
    let add_label = loc.pick("标记当前时间", "Add marker here");
    Some(
        panel
            .child(
                hstack(4.)
                    .w_full()
                    .child(
                        text_label(loc.pick("时间标记", "Time markers"), t.text_sm, t.text_dim)
                            .flex_1(),
                    )
                    .when(can_copy, |row| {
                        row.child(
                            Button::compact_icon("marker-copy", Icon::CopyImage, t)
                                .aria_label(copy_label)
                                .aria_expanded(open)
                                .tooltip(tip(copy_label, None))
                                .on_click(toggle_menu(state, InfoMenu::Markers)),
                        )
                    })
                    .child(
                        Button::compact_icon("marker-add", Icon::Plus, t)
                            .disabled(
                                !m.playback_view().is_loaded() || m.playback_view().state().is_live,
                            )
                            .aria_label(add_label)
                            .tooltip(tip(add_label, None))
                            .on_click(model_listener(model, move |this, _, _, cx| {
                                if this.playback().load_generation() == generation
                                    && this.app.visible_annotation_uri().is_some()
                                {
                                    this.add_time_marker(cx);
                                }
                            })),
                    ),
            )
            .when(open, |panel| {
                panel.children(
                    [
                        (
                            "marker-md",
                            loc.pick("复制为 Markdown", "Copy as Markdown"),
                            false,
                        ),
                        (
                            "marker-ffmeta",
                            loc.pick("复制为 FFmetadata", "Copy as FFmetadata"),
                            true,
                        ),
                    ]
                    .map(|(id, label, ffmeta)| {
                        let state = state.clone();
                        Button::ghost(id, t)
                            .w_full()
                            .justify_start()
                            .child(label)
                            .on_click(model_listener(model, move |this, _, _, cx| {
                                state.update(cx, |s, cx| {
                                    s.menu = InfoMenu::Closed;
                                    cx.notify();
                                });
                                if !this.settings().privacy_mode
                                    && this.playback().load_generation() == generation
                                    && this.app.visible_annotation_uri().is_some()
                                {
                                    if ffmeta {
                                        this.copy_markers_ffmetadata(cx);
                                    } else {
                                        this.copy_markers_markdown(cx);
                                    }
                                }
                            }))
                    }),
                )
            })
            .children(
                markers
                    .into_iter()
                    .map(|marker| marker_row(model, generation, marker, loc, t)),
            ),
    )
}

#[derive(IntoElement)]
struct InfoOverlay {
    model: Entity<WindowShell>,
    geom: InfoPanelGeometry,
}

pub(super) fn render_info_overlay(
    model: &Entity<WindowShell>,
    fullscreen: bool,
    window: &Window,
    cx: &App,
) -> impl IntoElement + use<> {
    InfoOverlay {
        model: model.clone(),
        geom: compute_info_panel_geometry(model.read(cx), fullscreen, window, ThemeTokens::of(cx)),
    }
}

impl gpui::RenderOnce for InfoOverlay {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let model = &self.model;
        let generation = model.read(cx).playback().load_generation();
        let state = window.use_keyed_state(("media-info-view", generation), cx, |_, _| {
            InfoState::default()
        });
        let view = *state.read(cx);
        let m = model.read(cx);
        let loc = m.ui_locale();
        let t = ThemeTokens::of(cx);
        let mono_font = ThemeFonts::of(cx).mono;
        let data = collect_info_panel_data(m, loc);
        let geom = self.geom;
        let stacked = stack_photo_details(geom.panel_w, f32::from(t.text_sm));
        let info_slot = m.chrome.probes.info_bounds.clone();
        let pinned = m.overlays.info_pinned;
        let dragging = m.overlays.info_drag.is_some();
        let cur_left = geom.left;
        let cur_top = geom.top;
        let pin_btn = Button::icon(
            "info-pin",
            if pinned { Icon::PinFill } else { Icon::Pin },
            t,
        )
        .stop_mouse_down(MouseButton::Left)
        .selected(pinned)
        .accent_when_selected(true)
        .tooltip(tip(
            if pinned {
                loc.pick(
                    "取消固定（按 Esc 可关闭）",
                    "Unpin Panel (Allow Esc to Close)",
                )
            } else {
                loc.pick("固定面板（按 Esc 不关闭）", "Pin Panel (Keep Open on Esc)")
            },
            None,
        ))
        .on_click(model_listener(model, |this, _, _, cx| {
            this.overlays.info_pinned = !this.overlays.info_pinned;
            this.wake_cursor(cx);
            this.notify_ui(cx);
        }));
        let close_btn = Button::icon("info-close", Icon::Close, t)
            .stop_mouse_down(MouseButton::Left)
            .tooltip(tip(loc.pick("关闭", "Close"), m.key_hint("toggle_info")))
            .on_click(model_listener(model, |this, _, _, cx| {
                this.overlays.info_open = false;
                this.overlays.info_drag = None;
                this.wake_cursor(cx);
                this.notify_ui(cx);
            }));
        let can_export = !m.settings().privacy_mode && data.rows().next().is_some();
        let report_open = can_export && view.menu == InfoMenu::Report;
        let label = loc.pick("复制和保存", "Copy and save");
        let header_actions = hstack(2.)
            .when(can_export, |d| {
                d.child(
                    Button::icon("info-more", Icon::More, t)
                        .aria_label(label)
                        .aria_expanded(report_open)
                        .selected(report_open)
                        .tooltip(tip(label, None))
                        .stop_mouse_down(MouseButton::Left)
                        .on_click(toggle_menu(&state, InfoMenu::Report)),
                )
            })
            .child(pin_btn)
            .child(close_btn)
            .into_any_element();
        let header = panel_header(m.info_label(), None, Some(header_actions), t, cx)
            .id("media-info-header")
            .cursor(if dragging {
                CursorStyle::ClosedHand
            } else {
                CursorStyle::OpenHand
            })
            .on_mouse_down(
                MouseButton::Left,
                model_listener(model, move |this, ev: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if ev.click_count >= 2 {
                        this.overlays.info_pos = None;
                        this.overlays.info_drag = None;
                        this.wake_cursor(cx);
                        this.notify_ui(cx);
                        return;
                    }
                    this.overlays.info_drag = Some((
                        f32::from(ev.position.x),
                        f32::from(ev.position.y),
                        cur_left,
                        cur_top,
                    ));
                    this.notify_ui(cx);
                }),
            );

        div()
            .id("media-info")
            .absolute()
            .left(px(geom.left))
            .map(|d| match geom.bottom {
                Some(bottom) => d.bottom(px(bottom)),
                None => d.top(px(geom.top)),
            })
            .w(px(geom.panel_w))
            .max_w(px(geom.panel_w))
            .max_h(px(geom.max_h))
            .flex()
            .flex_col()
            .rounded(t.radius_lg)
            .overflow_hidden()
            .bg(t.overlay)
            .border_1()
            .border_color(t.line_strong)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(header)
            .when(report_open, |d| {
                d.children(
                    [
                        (
                            "info-copy",
                            loc.pick("复制全部信息", "Copy all information"),
                            false,
                        ),
                        (
                            "info-save",
                            loc.pick("存成文本文件", "Save as text file"),
                            true,
                        ),
                    ]
                    .map(|(id, label, save)| {
                        let state = state.clone();
                        Button::ghost(id, t)
                            .w_full()
                            .justify_start()
                            .px(px(INFO_PANEL_PAD))
                            .child(label)
                            .on_click(model_listener(model, move |this, _, _, cx| {
                                state.update(cx, |s, cx| {
                                    s.menu = InfoMenu::Closed;
                                    cx.notify();
                                });
                                if this.playback().load_generation() != generation {
                                    return;
                                }
                                if save {
                                    this.save_info_report(cx);
                                } else if let Some(text) = this.info_report() {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                                    this.show_toast(
                                        this.ui_locale()
                                            .pick("已复制媒体信息", "Media information copied"),
                                        cx,
                                    );
                                }
                            }))
                    }),
                )
            })
            .child(
                div()
                    .id("media-info-scroll")
                    .track_scroll(&m.overlays.info_scroll)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .child(
                        vstack(10.)
                            .w_full()
                            .flex_none()
                            .p(px(INFO_PANEL_PAD))
                            .when_some(data.name.as_ref(), |d, (_, name)| {
                                d.child(
                                    ellipsis_text(name.clone())
                                        .text_size(t.text_md)
                                        .text_color(t.text_muted),
                                )
                            })
                            .children(
                                data.summary
                                    .rows()
                                    .collect::<Vec<_>>()
                                    .chunks(if stacked { 1 } else { 2 })
                                    .map(|pair| {
                                        hstack(8.).w_full().children(pair.iter().map(
                                            |(key, value)| {
                                                vstack(3.)
                                                    .flex_1()
                                                    .min_w_0()
                                                    .child(text_label(*key, t.text_xs, t.text_dim))
                                                    .child(text_label(
                                                        value.clone(),
                                                        t.text_lg,
                                                        t.text,
                                                    ))
                                            },
                                        ))
                                    }),
                            ),
                    )
                    .children(annotation_controls(model, &state, t, cx))
                    .children(
                        [
                            (
                                "info-exif",
                                loc.pick("拍摄参数", "Camera settings"),
                                !view.hide_exif,
                                &data.exif_rows,
                                true,
                            ),
                            (
                                "info-technical",
                                loc.pick("技术详情", "Technical details"),
                                view.technical,
                                &data.technical().cloned().collect::<Vec<_>>(),
                                false,
                            ),
                        ]
                        .into_iter()
                        .filter(|(_, _, _, rows, _)| !rows.is_empty())
                        .map(|(id, label, open, rows, exif)| {
                            let state = state.clone();
                            vstack(4.)
                                .flex_none()
                                .w_full()
                                .p(px(INFO_PANEL_PAD))
                                .border_t_1()
                                .border_color(t.line)
                                .child(
                                    Button::ghost(id, t)
                                        .w_full()
                                        .justify_between()
                                        .aria_label(label)
                                        .aria_expanded(open)
                                        .child(label)
                                        .child(if open { "⌄" } else { "›" })
                                        .on_click(move |_, _, cx| {
                                            state.update(cx, move |s, cx| {
                                                if exif {
                                                    s.hide_exif = !s.hide_exif;
                                                } else {
                                                    s.technical = !s.technical;
                                                }
                                                cx.notify();
                                            })
                                        }),
                                )
                                .when(open, |d| {
                                    d.children(rows.iter().cloned().map(|r| {
                                        render_info_detail_row(
                                            r,
                                            data.is_photo,
                                            stacked,
                                            mono_font.clone(),
                                            t,
                                        )
                                    }))
                                })
                        }),
                    ),
            )
            .child(super::kit::list_row::scroll_indicator(
                m.overlays.info_scroll.clone(),
                t,
            ))
            .child(
                canvas(move |b, _, _| info_slot.set(Some(b)), |_, _, _, _| {})
                    .absolute()
                    .inset_0()
                    .size_full(),
            )
    }
}

/// Renders a lightweight, non-interactive, click-through top-left text-only stats HUD
/// directly over the media viewport, sharing the single-source `MediaStats` formatter.
pub(super) fn render_stats_hud_overlay(
    model: &Entity<WindowShell>,
    fullscreen: bool,
    window: &Window,
    cx: &App,
) -> Option<impl IntoElement> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let mono_font = ThemeFonts::of(cx).mono;
    let data = collect_info_panel_data(m, loc);
    // Draw the same measured fields as the card, without filenames or EXIF.
    let mut picture = Vec::from_iter(data.summary.resolution);
    let mut sound = Vec::new();
    if m.playback_view().kind() == Some(Kind::Audio) {
        sound.extend(data.summary.codec);
    } else {
        picture.extend(data.summary.codec);
    }
    picture.extend(data.summary.zoom);
    picture.extend(data.picture);
    sound.extend(data.sound);
    sound.extend(data.summary.bitrate);
    let mut file = data.file;
    file.extend(data.summary.duration);
    file.extend(data.summary.size);
    let groups = [
        (loc.pick("画面", "Picture"), picture),
        (loc.pick("播放", "Playback"), data.playback),
        (loc.pick("声音", "Sound"), sound),
        (loc.pick("文件", "File"), file),
    ];
    if groups.iter().all(|(_, rows)| rows.is_empty()) {
        return None;
    }
    let geom = compute_info_panel_geometry(m, fullscreen, window, t);
    let label_color = rgba(STATS_HUD_LABEL);
    let value_color = rgba(STATS_HUD_VALUE);

    // Intentionally omit `.occlude()`, mouse listeners, and scroll handlers so all
    // clicks, drags, right-clicks, and wheel events pass straight through to `#video`.
    Some(
        vstack(3.)
            .absolute()
            .map(|d| match geom.bottom {
                Some(bottom) => {
                    let width = f32::from(window.viewport_size().width);
                    let right = width
                        - super::chrome::geometry::note_width(width, m.page_column().is_some());
                    d.bottom(px(bottom)).right(px(right + PAGE_MARGIN))
                }
                None => d.top(px(geom.default_top)).left(px(geom.side_margin)),
            })
            .max_w(px(geom.hud_max_w))
            .max_h(px(geom.max_h))
            .overflow_hidden()
            .px(px(10.))
            .py(px(8.))
            .rounded(t.radius_md)
            .bg(rgba(STATS_HUD_SCRIM))
            .font_family(mono_font)
            .text_size(t.text_xs)
            .children(groups.into_iter().filter(|(_, rows)| !rows.is_empty()).map(
                move |(title, rows)| {
                    vstack(2.)
                        .child(text_label(title, t.text_xs, label_color))
                        .children(rows.into_iter().map(move |(key, value)| {
                            div()
                                .w_full()
                                .min_w_0()
                                .flex()
                                .items_baseline()
                                .gap(px(10.))
                                .child(
                                    div()
                                        .flex_none()
                                        .whitespace_nowrap()
                                        .w(px(f32::from(t.text_xs)
                                            * if loc == UiLocale::En { 13. } else { 7. }))
                                        .text_color(label_color)
                                        .child(key),
                                )
                                .child(ellipsis_text(value).text_color(value_color))
                        }))
                },
            )),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        photo_exif_rows, photo_format, photo_resolution, show_photo_filename, stack_photo_details,
    };
    use iris_core::{locale::UiLocale, photo::ExifSummary};

    #[test]
    fn marker_list_keeps_all_rows_in_time_order_and_breaks_ties_by_id() {
        let mut annotations = iris_core::store::Annotations::default();
        for index in 0..50 {
            let id = format!("id-{index:02}");
            annotations.markers.insert(
                id.clone(),
                super::TimeMarker {
                    id,
                    position_ms: (49 - index) / 2 * 1000,
                    label: String::new(),
                    color: None,
                },
            );
        }
        let rows = super::ordered_markers(&annotations);
        assert_eq!(rows.len(), 50);
        assert_eq!(rows[0].id, "id-48");
        assert_eq!(rows[1].id, "id-49");
        assert_eq!(rows[49].id, "id-01");
    }

    #[test]
    fn rating_click_sets_or_clears_only_the_selected_star() {
        for stars in 1..=5 {
            assert_eq!(super::rating_after_click(0, stars), stars);
            assert_eq!(super::rating_after_click(stars, stars), 0);
        }
        assert_eq!(super::rating_after_click(5, 2), 2);
    }

    #[test]
    fn report_preserves_row_order_and_keeps_metadata_in_one_field() {
        let mut data = super::InfoPanelData::default();
        assert_eq!(data.report(), None);
        data.name = Some(("文件", "花.jpg".into()));
        data.exif_rows.push(("Model", "A\nB\tC\rD".into()));
        assert_eq!(
            data.report().as_deref(),
            Some("Iris\n文件\t花.jpg\nModel\tA B C D\n")
        );
    }

    #[test]
    fn photo_format_uses_specific_demuxers_and_never_infers_a_container_from_a_codec() {
        for loc in [UiLocale::En, UiLocale::ZhHans] {
            let fmt = loc.pick("格式", "Format");
            let codec = loc.pick("图像编码", "Image Codec");
            assert_eq!(
                photo_format(loc, "jpeg_pipe", "Motion JPEG"),
                Some((fmt, "JPEG"))
            );
            assert_eq!(photo_format(loc, "PNG_PIPE", ""), Some((fmt, "PNG")));
            assert_eq!(photo_format(loc, "webp_pipe", ""), Some((fmt, "WebP")));
            assert_eq!(photo_format(loc, "avif", "av1"), Some((fmt, "AVIF")));
            assert_eq!(
                photo_format(loc, "mov,mp4,m4a,3gp,3g2,mj2", "hevc"),
                Some((codec, "HEVC"))
            );
            assert_eq!(
                photo_format(loc, "image2", "Alliance for Open Media AV1"),
                Some((codec, "AV1"))
            );
            assert_eq!(photo_format(loc, "image2", ""), None);
            assert_eq!(photo_format(loc, "unknown_pipe", "unknown"), None);
        }
    }

    #[test]
    fn photo_preview_hint_requires_a_smaller_valid_long_edge_regardless_of_rotation() {
        for original in [(400, 40_000), (40_000, 400)] {
            assert!(super::reduced_photo_preview(original, (82, 8200)));
            assert!(super::reduced_photo_preview(original, (8200, 82)));
            assert!(!super::reduced_photo_preview(original, (400, 40_000)));
            assert!(!super::reduced_photo_preview(original, (0, 100)));
            assert!(!super::reduced_photo_preview((0, 40_000), (82, 8200)));
        }
    }

    #[test]
    fn photo_resolution_keeps_orientation_and_adds_pixel_count_for_large_images() {
        assert_eq!(photo_resolution(3840, 2160), "3840 × 2160 · 8.3 MP");
        assert_eq!(photo_resolution(6048, 8064), "6048 × 8064 · 48.8 MP");
        assert_eq!(photo_resolution(256, 256), "256 × 256");
        assert_eq!(
            photo_resolution(100_000, 100_000),
            "100000 × 100000 · 10000.0 MP"
        );
    }

    #[test]
    fn photo_exif_preserves_each_field_without_truncating_or_filling_missing_values() {
        assert_eq!(super::photo_capture_date("待定: 午后".into()), "待定: 午后");
        let lens = "長焦レンズ / 镜头 📷 ".repeat(8);
        let exif = ExifSummary {
            camera: Some("  ".into()),
            lens: Some(lens.clone()),
            focal_length: Some("1200mm".into()),
            aperture: Some("f/11.0".into()),
            exposure: Some("1/32000s".into()),
            iso: Some(102400),
            date_taken: Some("2026:12:12 15:01:02".into()),
            ..Default::default()
        };
        for loc in [UiLocale::ZhHans, UiLocale::En] {
            let rows = photo_exif_rows(loc, exif.clone());
            assert_eq!(rows.len(), 6);
            assert_eq!(rows[0].0, loc.pick("拍摄时间", "Date Taken"));
            assert_eq!(rows[0].1, "2026-12-12 15:01:02");
            assert_eq!(rows[1].1, lens);
            assert_eq!(rows[2].1, "1200 mm");
            assert_eq!(rows[3].1, "f/11.0");
            assert_eq!(rows[4].1, "1/32000 s");
            assert_eq!(rows[5], ("ISO", "102400".into()));
            assert!(photo_exif_rows(loc, ExifSummary::default()).is_empty());
        }
    }

    #[test]
    fn photo_exif_keeps_capture_precision_and_separates_equivalent_focal_length() {
        for loc in [UiLocale::ZhHans, UiLocale::En] {
            let exif = ExifSummary {
                date_taken: Some("2026:12:12 15:01:02.003 +05:30".into()),
                focal_length: Some("4.25mm".into()),
                focal_length_35mm: Some(26),
                exposure_bias: Some("-0.33".into()),
                ..Default::default()
            };
            let rows = photo_exif_rows(loc, exif);
            assert_eq!(rows[0].1, "2026-12-12 15:01:02.003 +05:30");
            assert_eq!(rows[1].1, "4.25 mm");
            assert_eq!(
                rows[2],
                (loc.pick("35 mm 等效焦距", "35 mm Equiv."), "26 mm".into())
            );
            assert_eq!(
                rows[3],
                (loc.pick("曝光补偿", "Exposure Bias"), "-0.33 EV".into())
            );
        }
    }

    #[test]
    fn photo_file_labels_keep_basenames_but_omit_remote_paths_and_queries() {
        assert!(show_photo_filename("文件 #1?.jpg", true));
        assert!(show_photo_filename("旅途📷.heic", false));
        for title in [
            "https://example.test/photo.jpg?secret=1",
            "photo?secret=1",
            "/share/photo.jpg",
            r"folder\photo.jpg",
        ] {
            assert!(!show_photo_filename(title, false));
        }
    }

    #[test]
    fn photo_labels_stack_in_narrow_panels_and_follow_text_size() {
        for size in [11., 12., 13., 15.] {
            assert!(stack_photo_details(180., size));
            assert!(!stack_photo_details(330., size));
        }
        assert!(!stack_photo_details(260., 12.));
        assert!(stack_photo_details(260., 15.));
    }

    #[test]
    fn pending_stats_keep_duration_without_guessing_the_decoder() {
        let rows = super::build_media_info_rows(
            None,
            Some(iris_core::library::Kind::Video),
            (1280, 720),
            0,
            false,
            UiLocale::En,
            62.,
        );
        assert_eq!(rows.summary.rows().count(), 2);
        assert_eq!(rows.technical().count(), 0);
        assert_eq!(
            rows.report().as_deref(),
            Some("Iris\nResolution\t1280 × 720\nDuration\t01:02\n")
        );
    }

    #[test]
    fn video_info_rows_normalize_container_codec_bitrate_split_and_drop_split() {
        use super::{build_media_info_rows, format_dropped_frames, format_video_bitrate};
        use iris_core::library::Kind;
        use iris_core::player::MediaStats;

        assert_eq!(format_video_bitrate(47_600_000.), "47.60 Mbps");
        assert_eq!(format_video_bitrate(850_000.), "850 kbps");

        let mp4_stats = MediaStats {
            file_name: "NARAKA  BLADEPOINT 2024.10.24 - 14.27.26.01.mp4".into(),
            file_size: 534 * 1024 * 1024,
            file_format: "mov,mp4,m4a,3gp,3g2,mj2".into(),
            resolution: Some((1920, 1080)),
            video_codec: "h264".into(),
            video_fps: Some(60.0),
            video_stream_bitrate: Some(47_600_000.),
            video_bitrate: Some(50_870_000.),
            pixel_format: "d3d11".into(),
            video_primaries: "bt.601-625".into(),
            video_gamma: "bt.1886".into(),
            hwdec: "d3d11va".into(),
            dropped_frames: Some(12),
            decoder_dropped_frames: Some(0),
            audio_codec: "aac".into(),
            audio_channels: "stereo".into(),
            audio_sample_rate: Some(48_000),
            ..Default::default()
        };

        for loc in [UiLocale::ZhHans, UiLocale::En] {
            let rows = build_media_info_rows(
                Some(&mp4_stats),
                Some(Kind::Video),
                (1920, 1080),
                0,
                true,
                loc,
                60.,
            );
            let get = |zh: &'static str, en: &'static str| {
                let key = loc.pick(zh, en);
                rows.rows()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| v.as_str())
            };
            assert_eq!(get("容器", "Container"), Some("MP4"));
            assert_eq!(get("时长", "Duration"), Some("01:00"));
            let summary = rows.summary.rows().collect::<Vec<_>>();
            assert_eq!(summary.len(), 4);
            assert_eq!(summary[0].1, "1920 × 1080");
            assert_eq!(summary[1].1, "H.264");
            assert_eq!(summary[2].1, "01:00");
            assert_eq!(get("编码", "Codec"), Some("H.264"));
            assert_eq!(get("视频码率", "Video Bitrate"), Some("47.60 Mbps"));
            assert_eq!(get("实时码率", "Live Bitrate"), Some("50.87 Mbps"));
            assert_eq!(
                get("丢帧", "Dropped Frames"),
                Some(loc.pick("VO 12 / 解码 0", "VO 12 / Decoder 0"))
            );
            assert_eq!(get("音频", "Audio"), Some("AAC · stereo · 48.0 kHz"));
        }

        // MKV without static container track bitrate must label live packet bitrate explicitly
        // as Live Bitrate (never generic Video Bitrate).
        let mkv_stats = MediaStats {
            file_name: "movie.mkv".into(),
            file_format: "matroska,webm".into(),
            video_codec: "hevc".into(),
            video_stream_bitrate: None,
            video_bitrate: Some(12_340_000.),
            dropped_frames: Some(0),
            decoder_dropped_frames: Some(0),
            audio_codec: "opus".into(),
            audio_channels: "5.1".into(),
            audio_sample_rate: Some(48_000),
            ..Default::default()
        };
        for loc in [UiLocale::ZhHans, UiLocale::En] {
            let rows = build_media_info_rows(
                Some(&mkv_stats),
                Some(Kind::Video),
                (3840, 2160),
                2,
                true,
                loc,
                f64::NAN,
            );
            let get = |zh: &'static str, en: &'static str| {
                let key = loc.pick(zh, en);
                rows.rows()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| v.as_str())
            };
            assert_eq!(get("容器", "Container"), Some("MKV"));
            assert_eq!(get("时长", "Duration"), None);
            assert_eq!(get("编码", "Codec"), Some("H.265 (HEVC)"));
            assert_eq!(get("视频码率", "Video Bitrate"), None);
            assert_eq!(get("实时码率", "Live Bitrate"), Some("12.34 Mbps"));
            assert_eq!(
                get("丢帧", "Dropped Frames"),
                Some(loc.pick("VO 0 / 解码 0", "VO 0 / Decoder 0"))
            );
            assert_eq!(get("音频", "Audio"), Some("Opus · 5.1 · 48.0 kHz"));
        }

        // Dropped frames omitted when neither VO nor decoder counter is available.
        assert_eq!(format_dropped_frames(UiLocale::ZhHans, None, None), None);
        assert_eq!(
            format_dropped_frames(UiLocale::ZhHans, Some(3), Some(2)).as_deref(),
            Some("VO 3 / 解码 2")
        );
        assert_eq!(
            format_dropped_frames(UiLocale::En, Some(-1), Some(4)).as_deref(),
            Some("VO 0 / Decoder 4")
        );
    }

    #[test]
    fn info_panel_stays_on_same_side_in_fullscreen_and_clamps_dragged_position() {
        use super::{clamp_info_panel_position, panel_on_left};
        use iris_core::settings::Side;

        // Default side matches windowed & fullscreen consistently (#319).
        assert!(panel_on_left(Side::Left));
        assert!(!panel_on_left(Side::Right));

        // Dragging outside the viewport clamps cleanly inside margins.
        assert_eq!(
            clamp_info_panel_position((-100., -50.), 1920., 1080., 330., 300., 48., 12.),
            (12., 48.)
        );
        assert_eq!(
            clamp_info_panel_position((3000., 2000.), 1920., 1080., 330., 300., 48., 12.),
            (1578., 768.)
        );
        assert_eq!(
            clamp_info_panel_position((600., 320.), 1920., 1080., 330., 300., 48., 12.),
            (600., 320.)
        );
    }

    #[test]
    fn top_center_osd_stays_centered_when_info_card_does_not_overlap_center() {
        use super::{FeedbackPlacement, resolve_feedback_placement};
        use iris_core::settings::OsdAnchor;

        // 2560px fullscreen & 1654px windowed with top-left 330px card: TopCenter stays
        // truly centered with symmetric margins (no crooked inset).
        for (window_w, info_x) in [(2560., 20.), (1654., 12.), (1280., 12.)] {
            assert_eq!(
                resolve_feedback_placement(
                    OsdAnchor::TopCenter,
                    window_w,
                    50.,
                    28.,
                    Some((info_x, 56., 330., 340.)),
                ),
                FeedbackPlacement {
                    anchor: OsdAnchor::TopCenter,
                    insets: None,
                },
                "window_w={window_w} must keep TopCenter OSD truly centered"
            );
        }

        // Narrow window or card dragged onto top-center drops cleanly to BottomCenter (still centered).
        assert_eq!(
            resolve_feedback_placement(
                OsdAnchor::TopCenter,
                800.,
                50.,
                28.,
                Some((12., 56., 330., 340.)),
            ),
            FeedbackPlacement {
                anchor: OsdAnchor::BottomCenter,
                insets: None,
            }
        );
        assert_eq!(
            resolve_feedback_placement(
                OsdAnchor::TopCenter,
                1920.,
                50.,
                28.,
                Some((800., 48., 330., 340.)),
            ),
            FeedbackPlacement {
                anchor: OsdAnchor::BottomCenter,
                insets: None,
            }
        );

        // Card dragged lower than the top pill band never displaces TopCenter.
        assert_eq!(
            resolve_feedback_placement(
                OsdAnchor::TopCenter,
                800.,
                50.,
                28.,
                Some((200., 200., 330., 340.)),
            ),
            FeedbackPlacement {
                anchor: OsdAnchor::TopCenter,
                insets: None,
            }
        );

        // TopLeft anchor clears a top-left card cleanly when room permits.
        assert_eq!(
            resolve_feedback_placement(
                OsdAnchor::TopLeft,
                1280.,
                50.,
                28.,
                Some((12., 56., 330., 340.)),
            ),
            FeedbackPlacement {
                anchor: OsdAnchor::TopLeft,
                insets: Some((354., 16.)),
            }
        );
    }
}
