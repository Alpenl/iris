//! Appearance page top visual block (live 16:10 mini-window preview + 3×2 theme
//! swatch grid) and Tracks page live subtitle preview canvas.

use super::{
    SettingsCommand, catalog::timeline_caption, highlight_wash, on_activate, tr,
    types::PluginThemeEntry,
};
use crate::ui::kit::{
    ThemeTokens, builtin_themes, icons,
    tokens::{rgb_opaque, with_alpha},
};
use gpui::{
    App, Bounds, Div, FontWeight, ObjectFit, RenderImage, Rgba, Role, SharedString, Stateful,
    Window, canvas, div, fill, img, linear_color_stop, linear_gradient, point, prelude::*, px,
    relative, rgb, rgba, size,
};
use iris_data::config::{Change, Preferences};
use std::sync::{Arc, OnceLock};

const SCENE_W: usize = 320;
const SCENE_H: usize = 200;
const PLAY_TRI_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><path fill="currentColor" d="M1 0l8 5-8 5z"/></svg>"#;
const ENERGY_POINTS: &[(f32, f32)] = &[
    (0.00, 0.14),
    (0.08, 0.22),
    (0.17, 0.57),
    (0.25, 0.25),
    (0.31, 0.30),
    (0.39, 0.88),
    (0.46, 0.96),
    (0.54, 0.32),
    (0.62, 0.36),
    (0.70, 0.72),
    (0.77, 0.64),
    (0.87, 0.22),
    (1.00, 0.18),
];

fn sample_curve(x: f32, pts: &[(f32, f32)], smooth: bool) -> f32 {
    if x <= pts[0].0 {
        return pts[0].1;
    }
    for pair in pts.windows(2) {
        let ((x0, y0), (x1, y1)) = (pair[0], pair[1]);
        if x <= x1 {
            let t = ((x - x0) / (x1 - x0).max(1e-4)).clamp(0., 1.);
            let s = if smooth { t * t * (3. - 2. * t) } else { t };
            return y0 + (y1 - y0) * s;
        }
    }
    pts[pts.len() - 1].1
}

fn mini_energy_curve(accent: Rgba) -> impl IntoElement {
    let ink = with_alpha(accent, 0.40);
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            if w <= 1. || h <= 1. {
                return;
            }
            for i in 0..w.ceil() as usize {
                let x = i as f32;
                let col_w = (w - x).min(1.);
                let bar_h =
                    (sample_curve((x + col_w * 0.5) / w, ENERGY_POINTS, true) * h).clamp(0., h);
                if bar_h > 0. {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left() + px(x), bounds.bottom() - px(bar_h)),
                            size(px(col_w), px(bar_h)),
                        ),
                        ink,
                    ));
                }
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .right_0()
    .bottom(px(3.))
}

#[inline]
fn rgb_f(hex: u32) -> [f32; 3] {
    [
        ((hex >> 16) & 0xff) as f32,
        ((hex >> 8) & 0xff) as f32,
        (hex & 0xff) as f32,
    ]
}

#[inline]
fn lerp_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0., 1.);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

/// Precomputes the 320×200 twilight landscape BGRA pixels with 1D ridge curves
/// evaluated once per column (320× instead of 64,000×) and squared-radius sun culling.
pub(super) fn rasterize_preview_pixels() -> Vec<u8> {
    let (sky_top, sky_horizon, sun_col) = (rgb_f(0x27_385c), rgb_f(0xd9_8a6a), rgb_f(0xff_e0b0));
    let (ridge_far, ridge_mid, ridge_near) = (rgb_f(0x6a_5a78), rgb_f(0x3a_3d5c), rgb_f(0x1c_2238));
    let far_pts: &[(f32, f32)] = &[
        (0., 128.),
        (60., 88.),
        (102., 116.),
        (154., 70.),
        (214., 122.),
        (260., 98.),
        (320., 132.),
    ];
    let mut ridges = [[0.0f32; 3]; SCENE_W];
    for (x, slot) in ridges.iter_mut().enumerate() {
        let xf = x as f32 + 0.5;
        *slot = [
            sample_curve(xf, far_pts, false),
            148. - 14. * (xf * 0.022 + 0.4).sin() - 9. * (xf * 0.055 - 0.9).sin(),
            176. - 8. * (xf * 0.03 + 1.2).sin() - 5. * (xf * 0.068).sin(),
        ];
    }
    let ridge_cols = [ridge_far, ridge_mid, ridge_near];
    let mut bgra = vec![0u8; SCENE_W * SCENE_H * 4];
    for (y, row) in bgra
        .as_chunks_mut::<{ SCENE_W * 4 }>()
        .0
        .iter_mut()
        .enumerate()
    {
        let yf = y as f32 + 0.5;
        let dy = yf - 98.;
        let dy_sq = dy * dy;
        let sky = lerp_rgb(sky_top, sky_horizon, yf / (SCENE_H as f32 * 0.72));
        for (x, px_out) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let mut color = sky;
            let dx = x as f32 + 0.5 - 212.;
            let dist_sq = dx * dx + dy_sq;
            if dist_sq < 44. * 44. {
                let dist = dist_sq.sqrt();
                color = lerp_rgb(color, sun_col, (1. - dist / 44.).powi(2) * 0.24);
                if dist < 18. {
                    color = lerp_rgb(color, sun_col, (17.5 - dist).clamp(0., 1.));
                }
            }
            for (ridge_y, col) in ridges[x].into_iter().zip(ridge_cols) {
                if yf >= ridge_y - 1. {
                    color = lerp_rgb(color, col, (yf - (ridge_y - 0.5)).clamp(0., 1.));
                }
            }
            px_out[0] = color[2].round().clamp(0., 255.) as u8;
            px_out[1] = color[1].round().clamp(0., 255.) as u8;
            px_out[2] = color[0].round().clamp(0., 255.) as u8;
            px_out[3] = 255;
        }
    }
    bgra
}

/// Rasterizes the mockup's twilight landscape into a BGRA `RenderImage` so the
/// mini preview and subtitle preview render true gradients (GPUI `svg()` is monochrome).
pub(super) fn build_preview_scene() -> Arc<RenderImage> {
    static PIXELS: OnceLock<Vec<u8>> = OnceLock::new();
    let bgra = PIXELS.get_or_init(rasterize_preview_pixels).clone();
    let pixels = image::RgbaImage::from_raw(SCENE_W as u32, SCENE_H as u32, bgra)
        .expect("preview scene buffer matches dimensions");
    Arc::new(RenderImage::new([image::Frame::new(pixels)]))
}

/// The controls lie on the lower edge of the picture, light in every theme.
fn mini_dock(prefs: &Preferences, t: ThemeTokens) -> Div {
    let base = div()
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .flex()
        .flex_col()
        .gap(px(5.))
        .px(px(9.))
        .pt(px(16.))
        .pb(px(8.))
        .bg(linear_gradient(
            180.,
            linear_color_stop(rgba(0), 0.),
            linear_color_stop(rgba(0x000000b3), 1.),
        ));

    base.when(prefs.timeline_visibility != "hidden", |d| {
        d.child(
            div()
                .relative()
                .h(px(14.))
                .w_full()
                .overflow_hidden()
                .flex()
                .items_end()
                .when(prefs.timeline_style == "energy", |d| {
                    d.child(mini_energy_curve(t.accent))
                })
                .child(
                    div()
                        .w_full()
                        .h(px(3.))
                        .bg(rgba(0xffffff4d))
                        .child(div().h_full().w(relative(0.42)).bg(t.accent)),
                ),
        )
    })
    .child(
        div()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(7.))
            .children(
                [
                    (6., rgba(0xffffffb3)),
                    (8., rgb(0xffffff)),
                    (6., rgba(0xffffffb3)),
                ]
                .map(|(sz, col)| icons::render_bytes(PLAY_TRI_SVG, px(sz), col)),
            ),
    )
}

fn mini_window(
    prefs: &Preferences,
    scene: &Arc<RenderImage>,
    t: ThemeTokens,
    english: bool,
) -> Stateful<Div> {
    let line = |width: f32, color: Rgba| div().h(px(4.)).w(relative(width)).bg(color);
    let column = div()
        .w(relative(0.3))
        .h_full()
        .flex_none()
        .p(px(9.))
        .flex()
        .flex_col()
        .gap(px(9.))
        .child(line(0.7, t.text))
        .children([true, false, false, false].map(|current| {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .flex_none()
                        .w(px(30.))
                        .h(px(18.))
                        .rounded(px(3.))
                        .bg(t.selected),
                )
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(line(0.9, t.text_dim))
                        .child(line(0.5, if current { t.accent } else { t.line_strong })),
                )
        }));
    let picture = div()
        .relative()
        .flex_1()
        .h_full()
        .overflow_hidden()
        .bg(rgb(0x000000))
        .child(
            img(scene.clone())
                .absolute()
                .inset_0()
                .size_full()
                .object_fit(ObjectFit::Cover),
        )
        .when(!prefs.frameless_window, |d| {
            d.child(
                div()
                    .absolute()
                    .top(px(8.))
                    .left(px(9.))
                    .flex()
                    .gap(px(4.))
                    .children(
                        (0..3).map(|_| div().size(px(5.)).rounded(t.r_pill).bg(rgba(0xffffff99))),
                    ),
            )
        })
        .child(mini_dock(prefs, t));

    div()
        .id("settings-mini-preview")
        .role(Role::Image)
        .aria_label(tr(
            english,
            "按当前外观设置显示的 Iris 窗口预览",
            "Live preview of the Iris window with current appearance settings",
        ))
        .w_full()
        .h(px(212.))
        .overflow_hidden()
        .rounded(t.r_lg)
        .bg(t.bg)
        .border_1()
        .border_color(t.line)
        .flex()
        .child(picture)
        .child(column)
}

struct SwatchCard {
    id: (&'static str, usize),
    a11y_id: SharedString,
    name: SharedString,
    selected: bool,
    builtin: bool,
    colors: [Rgba; 5],
}

fn swatch_card(
    card: SwatchCard,
    t: ThemeTokens,
    on_select: impl Fn(&mut Window, &mut App) + Clone + 'static,
) -> Stateful<Div> {
    let SwatchCard {
        id,
        a11y_id,
        name,
        selected,
        builtin,
        colors: [bg, surface, accent, line, line_strong],
    } = card;
    let swatch = div()
        .relative()
        .size_full()
        .overflow_hidden()
        .when(builtin, |d| d.rounded(t.r_md))
        .bg(bg)
        .border_1()
        .border_color(line_strong)
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .left(relative(0.68))
                .bg(surface)
                .border_l_1()
                .border_color(line),
        )
        .child(
            div()
                .absolute()
                .left(px(if builtin { 8. } else { 6. }))
                .bottom(px(if builtin { 9. } else { 7. }))
                .w(relative(0.44))
                .h(px(3.))
                .bg(accent),
        );

    on_activate(
        div()
            .id(id)
            .accessibility_id(a11y_id)
            .role(Role::Button)
            .aria_label(name.clone())
            .aria_selected(selected)
            .cursor_pointer()
            .when(!builtin, |d| d.w(px(108.)))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(if builtin { 6. } else { 5. }))
            .text_size(t.text_sm)
            .when(builtin, |d| d.line_height(relative(1.25)))
            .when(selected, |d| d.text_color(t.text))
            .when(!selected, |d| {
                d.text_color(t.text_dim)
                    .hover(move |s| s.text_color(t.text))
            })
            .focus_visible(move |s| s.bg(t.hover).text_color(t.accent)),
        on_select,
    )
    .child(
        div()
            .w_full()
            .h(px(if builtin { 88. } else { 56. }))
            .p(px(2.))
            .when(builtin, |d| d.rounded(t.r_md + px(4.)))
            .border_2()
            .border_color(if selected { t.accent } else { rgba(0) })
            .child(swatch),
    )
    .child(
        div()
            .w_full()
            .when(builtin, |d| d.min_h(px(32.)))
            .text_center()
            .child(name),
    )
}

/// Top visual block of the Appearance page: live preview on the left, 3×2 theme
/// swatch grid on the right, plus verified plugin themes for explicit review.
pub(super) fn appearance_hero(
    prefs: &Preferences,
    plugin_themes: &[PluginThemeEntry],
    scene: &Arc<RenderImage>,
    t: ThemeTokens,
    english: bool,
    highlighted: bool,
    on_select_theme: impl Fn(SettingsCommand, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let themes = builtin_themes();
    let using_plugin = plugin_themes.iter().any(|item| item.selected);
    let scale = (f32::from(t.text_md) / 13.).max(1.);
    let grid_w = (288. * scale).round().min(360.);
    let grid_row = |start: usize| {
        div().w_full().flex().items_start().gap(px(8.)).children(
            themes[start..start + 3]
                .iter()
                .enumerate()
                .map(|(i, info)| {
                    let idx = start + i;
                    let selected = !using_plugin && prefs.theme.eq_ignore_ascii_case(info.id);
                    let id = info.id.to_owned();
                    let cb = on_select_theme.clone();
                    let st = ThemeTokens::for_theme(info.id);
                    div().flex_1().min_w(px(0.)).child(swatch_card(
                        SwatchCard {
                            id: ("settings-theme", idx),
                            a11y_id: SharedString::from(format!("settings-theme-{}", info.id)),
                            name: info.display_name(english).into(),
                            selected,
                            builtin: true,
                            colors: [st.bg, st.surface, st.accent, st.line, st.line_strong],
                        },
                        t,
                        move |window, cx| {
                            cb(SettingsCommand::Save(Change::Theme(id.clone())), window, cx)
                        },
                    ))
                }),
        )
    };

    let plugin_label = tr(
        english,
        "插件主题 · 在当前播放窗口确认",
        "Plugin themes · Review in this player window",
    );
    let plugin_strip = (!plugin_themes.is_empty()).then(|| {
        div()
            .w_full()
            .pt(px(14.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .text_size(t.text_sm)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text_dim)
                    .child(plugin_label),
            )
            .child(
                div()
                    .id("settings-plugin-themes")
                    .role(Role::Group)
                    .aria_label(plugin_label)
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .children(plugin_themes.iter().enumerate().map(|(idx, pt)| {
                        let owner = pt.owner.clone();
                        let a11y_id = format!("settings-plugin-theme-{}", owner.id());
                        let cb = on_select_theme.clone();
                        swatch_card(
                            SwatchCard {
                                id: ("settings-plugin-theme", idx),
                                a11y_id: SharedString::from(a11y_id),
                                name: pt.label.clone().into(),
                                selected: pt.selected,
                                builtin: false,
                                colors: [
                                    rgb_opaque(pt.window_rgb),
                                    rgb_opaque(pt.panel_rgb),
                                    rgb_opaque(pt.accent_rgb),
                                    t.line,
                                    t.line_strong,
                                ],
                            },
                            t,
                            move |window, cx| {
                                cb(
                                    SettingsCommand::ReviewPluginTheme(owner.clone()),
                                    window,
                                    cx,
                                )
                            },
                        )
                    })),
            )
    });

    div()
        .relative()
        .w_full()
        .pb(px(8.))
        .when(highlighted, |d| d.child(highlight_wash(t)))
        .flex()
        .flex_col()
        .child(
            div()
                .w_full()
                .flex()
                .items_start()
                .gap(px(20.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(mini_window(prefs, scene, t, english))
                        .child(
                            div()
                                .text_size(t.text_sm)
                                .text_color(t.text_dim)
                                .child(timeline_caption(prefs, english)),
                        ),
                )
                .child(
                    div()
                        .id("settings-theme-grid")
                        .role(Role::Group)
                        .aria_label(tr(english, "主题", "Theme"))
                        .w(px(grid_w))
                        .flex_none()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(grid_row(0))
                        .child(grid_row(3)),
                ),
        )
        .children(plugin_strip)
}

/// Live subtitle style preview matching `mock/index.html`'s `subs()` block.
pub(super) fn subtitle_preview(
    prefs: &Preferences,
    scene: &Arc<RenderImage>,
    t: ThemeTokens,
    english: bool,
) -> Div {
    let sample = tr(
        english,
        "天黑之前，我们就能翻过那座山",
        "Before nightfall, we can cross that ridge",
    );
    let caption = tr(
        english,
        "字号、位置、第二字幕和输出设备，播放时在字幕与音轨面板里调。",
        "Size, position, secondary track, and audio device are adjusted in the playback track panel.",
    );
    let font_family: SharedString = if prefs.sub_font.trim().is_empty() {
        t.font_ui.into()
    } else {
        prefs.sub_font.clone().into()
    };
    let bg_alpha = f32::from(prefs.sub_bg_opacity.min(100)) / 100.0;
    let stroke = (prefs.sub_border.clamp(0., 10.) * 0.35) as f32;
    let shadow = (prefs.sub_shadow.clamp(0., 10.) * 0.45) as f32;
    let black = rgb(0x000000);
    let stroke_color = with_alpha(black, if stroke > 0.05 { 0.96 } else { 0.0 });
    let shadow_color = with_alpha(black, if shadow > 0.05 { 0.78 } else { 0.0 });
    let diag = stroke * 0.7;
    let offsets = [
        (-stroke, 0.),
        (stroke, 0.),
        (0., -stroke),
        (0., stroke),
        (-diag, -diag),
        (diag, -diag),
        (-diag, diag),
        (diag, diag),
    ];
    let text_layer = |dx: f32, dy: f32, col: Rgba| {
        div()
            .absolute()
            .left(px(10. + dx))
            .top(px(3. + dy))
            .text_color(col)
            .whitespace_nowrap()
            .child(sample)
    };

    div()
        .w_full()
        .flex_none()
        .flex()
        .flex_col()
        .gap(px(8.))
        .pb(px(8.))
        .child(
            div()
                .id("settings-subtitle-preview")
                .role(Role::Image)
                .aria_label(tr(
                    english,
                    "字幕样式实时预览",
                    "Live subtitle style preview",
                ))
                .relative()
                .w_full()
                .h(px(150.))
                .overflow_hidden()
                .rounded(t.r_lg)
                .border_1()
                .border_color(t.line)
                .child(
                    img(scene.clone())
                        .absolute()
                        .inset_0()
                        .size_full()
                        .rounded(t.r_lg)
                        .object_fit(ObjectFit::Cover),
                )
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom(px(16.))
                        .flex()
                        .justify_center()
                        .px(px(12.))
                        .child(
                            div()
                                .relative()
                                .px(px(10.))
                                .py(px(3.))
                                .bg(with_alpha(black, bg_alpha))
                                .font_family(font_family)
                                .text_size(px(21.))
                                .line_height(relative(1.3))
                                .when(shadow > 0.05, |d| {
                                    d.child(text_layer(shadow, shadow, shadow_color))
                                })
                                .when(stroke > 0.05, |d| {
                                    d.children(
                                        offsets
                                            .into_iter()
                                            .map(|(dx, dy)| text_layer(dx, dy, stroke_color)),
                                    )
                                })
                                .child(
                                    div()
                                        .relative()
                                        .text_color(rgb(0xffffff))
                                        .whitespace_nowrap()
                                        .child(sample),
                                ),
                        ),
                ),
        )
        .child(
            div()
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(caption),
        )
}
