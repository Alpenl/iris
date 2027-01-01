//! Appearance page top visual block (live 16:10 mini-window preview + 3×2 theme
//! swatch grid) and Tracks page live subtitle preview canvas.

use super::{catalog::timeline_caption, on_activate, tr, types::PluginThemeEntry};
use crate::ui::kit::{
    ThemeTokens, builtin_themes, icons,
    tokens::{rgb_opaque, with_alpha},
};
use gpui::{
    App, Bounds, Div, FontWeight, ObjectFit, RenderImage, Rgba, Role, SharedString, Stateful,
    Window, canvas, div, fill, img, point, prelude::*, px, relative, rgb, rgba, size,
};
use iris_data::config::Preferences;
use std::sync::Arc;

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

/// Rasterizes the mockup's twilight landscape into a BGRA `RenderImage` so the
/// mini preview and subtitle preview render true gradients (GPUI `svg()` is monochrome).
pub(super) fn build_preview_scene() -> Arc<RenderImage> {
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

    let mut bgra = vec![0u8; SCENE_W * SCENE_H * 4];
    for y in 0..SCENE_H {
        let yf = y as f32 + 0.5;
        let sky = lerp_rgb(sky_top, sky_horizon, yf / (SCENE_H as f32 * 0.72));
        for x in 0..SCENE_W {
            let xf = x as f32 + 0.5;
            let mut color = sky;
            let dist = ((xf - 212.).powi(2) + (yf - 98.).powi(2)).sqrt();
            if dist < 44. {
                color = lerp_rgb(color, sun_col, (1. - dist / 44.).powi(2) * 0.24);
            }
            if dist < 18. {
                color = lerp_rgb(color, sun_col, (17.5 - dist).clamp(0., 1.));
            }
            for (ridge_y, col) in [
                (sample_curve(xf, far_pts, false), ridge_far),
                (
                    148. - 14. * (xf * 0.022 + 0.4).sin() - 9. * (xf * 0.055 - 0.9).sin(),
                    ridge_mid,
                ),
                (
                    176. - 8. * (xf * 0.03 + 1.2).sin() - 5. * (xf * 0.068).sin(),
                    ridge_near,
                ),
            ] {
                if yf >= ridge_y - 1. {
                    color = lerp_rgb(color, col, (yf - (ridge_y - 0.5)).clamp(0., 1.));
                }
            }
            let idx = (y * SCENE_W + x) * 4;
            bgra[idx] = color[2].round().clamp(0., 255.) as u8;
            bgra[idx + 1] = color[1].round().clamp(0., 255.) as u8;
            bgra[idx + 2] = color[0].round().clamp(0., 255.) as u8;
            bgra[idx + 3] = 255;
        }
    }

    let pixels = image::RgbaImage::from_raw(SCENE_W as u32, SCENE_H as u32, bgra)
        .expect("preview scene buffer matches dimensions");
    Arc::new(RenderImage::new([image::Frame::new(pixels)]))
}

fn mini_dock(prefs: &Preferences, t: ThemeTokens) -> Div {
    let floating = prefs.dock_style == "floating";
    let base = div()
        .flex()
        .flex_col()
        .gap(px(5.))
        .px(px(9.))
        .py(px(6.))
        .bg(if floating { t.overlay } else { t.surface })
        .when(floating, |d| {
            d.absolute()
                .left(relative(0.10))
                .right(relative(0.10))
                .bottom(px(9.))
                .rounded(px(6.))
                .border_1()
                .border_color(t.line_strong)
        })
        .when(!floating, |d| {
            d.flex_none().border_t_1().border_color(t.line)
        });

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
                        .bg(t.line_strong)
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
                [(6., t.text_dim), (8., t.text_muted), (6., t.text_dim)]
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
    let floating = prefs.dock_style == "floating";
    let sidebar_left = prefs.sidebar_side == "left";
    let sidebar = div()
        .w(relative(0.27))
        .h_full()
        .flex_none()
        .bg(t.surface)
        .when(sidebar_left, |d| d.border_r_1().border_color(t.line))
        .when(!sidebar_left, |d| d.border_l_1().border_color(t.line))
        .p(px(7.))
        .flex()
        .flex_col()
        .gap(px(6.))
        .children([false, true, false, false].map(|active| {
            div()
                .h(px(13.))
                .when(active, |d| d.rounded(px(2.)))
                .bg(if active { t.selected } else { t.hover })
        }));
    let picture = div()
        .relative()
        .flex_1()
        .h_full()
        .overflow_hidden()
        .bg(t.bg)
        .child(
            img(scene.clone())
                .absolute()
                .inset_0()
                .size_full()
                .object_fit(ObjectFit::Cover),
        )
        .when(floating, |d| d.child(mini_dock(prefs, t)));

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
        .flex_col()
        .when(!prefs.frameless_window, |d| {
            d.child(
                div()
                    .flex_none()
                    .h(px(16.))
                    .rounded_t(t.r_lg)
                    .px(px(6.))
                    .bg(t.titlebar_bg)
                    .border_b_1()
                    .border_color(t.line)
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .children(
                        (0..3).map(|_| div().size(px(5.)).rounded(t.r_pill).bg(t.text_faint)),
                    ),
            )
        })
        .child(div().flex_1().min_h(px(0.)).w_full().flex().map(|d| {
            if sidebar_left {
                d.child(sidebar).child(picture)
            } else {
                d.child(picture).child(sidebar)
            }
        }))
        .when(!floating, |d| d.child(mini_dock(prefs, t)))
}

struct SwatchPalette {
    bg: Rgba,
    surface: Rgba,
    accent: Rgba,
    line: Rgba,
    line_strong: Rgba,
}

struct SwatchCard {
    id: (&'static str, usize),
    a11y_id: SharedString,
    name: SharedString,
    selected: bool,
    builtin: bool,
    palette: SwatchPalette,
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
        palette,
    } = card;
    let swatch = div()
        .relative()
        .size_full()
        .overflow_hidden()
        .when(builtin, |d| d.rounded(t.r_md))
        .bg(palette.bg)
        .border_1()
        .border_color(palette.line_strong)
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .left(relative(0.68))
                .bg(palette.surface)
                .border_l_1()
                .border_color(palette.line),
        )
        .child(
            div()
                .absolute()
                .left(px(if builtin { 8. } else { 6. }))
                .bottom(px(if builtin { 9. } else { 7. }))
                .w(relative(0.44))
                .h(px(3.))
                .bg(palette.accent),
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
            .focus_visible(move |s| s.border_color(t.accent)),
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
/// swatch grid on the right, plus optional authorized plugin theme swatches below.
pub(super) fn appearance_hero(
    prefs: &Preferences,
    plugin_themes: &[PluginThemeEntry],
    scene: &Arc<RenderImage>,
    t: ThemeTokens,
    english: bool,
    highlighted: bool,
    on_select_theme: impl Fn(String, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let themes = builtin_themes();
    let scale = (f32::from(t.text_md) / 13.).max(1.);
    let grid_w = (288. * scale).round().min(360.);
    let grid_row = |start: usize| {
        div().w_full().flex().items_start().gap(px(8.)).children(
            themes[start..start + 3]
                .iter()
                .enumerate()
                .map(|(i, info)| {
                    let idx = start + i;
                    let selected = prefs.theme.eq_ignore_ascii_case(info.id);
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
                            palette: SwatchPalette {
                                bg: st.bg,
                                surface: st.surface,
                                accent: st.accent,
                                line: st.line,
                                line_strong: st.line_strong,
                            },
                        },
                        t,
                        move |window, cx| cb(id.clone(), window, cx),
                    ))
                }),
        )
    };

    let plugin_label = tr(english, "插件主题", "Plugin themes");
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
                        let theme_id = pt.theme_id.clone();
                        let cb = on_select_theme.clone();
                        swatch_card(
                            SwatchCard {
                                id: ("settings-plugin-theme", idx),
                                a11y_id: SharedString::from(format!(
                                    "settings-plugin-theme-{}",
                                    pt.plugin_id
                                )),
                                name: pt.label.clone().into(),
                                selected: prefs.theme == pt.theme_id,
                                builtin: false,
                                palette: SwatchPalette {
                                    bg: rgb_opaque(pt.window_rgb),
                                    surface: rgb_opaque(pt.panel_rgb),
                                    accent: rgb_opaque(pt.accent_rgb),
                                    line: t.line,
                                    line_strong: t.line_strong,
                                },
                            },
                            t,
                            move |window, cx| cb(theme_id.clone(), window, cx),
                        )
                    })),
            )
    });

    div()
        .relative()
        .w_full()
        .pb(px(8.))
        .when(highlighted, |d| {
            d.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(-10.))
                    .right(px(-10.))
                    .rounded(t.r_sm)
                    .bg(t.accent_tint),
            )
        })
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
                                    d.child(
                                        div()
                                            .absolute()
                                            .left(px(10. + shadow))
                                            .top(px(3. + shadow))
                                            .text_color(shadow_color)
                                            .whitespace_nowrap()
                                            .child(sample),
                                    )
                                })
                                .when(stroke > 0.05, |d| {
                                    d.children(offsets.into_iter().map(|(dx, dy)| {
                                        div()
                                            .absolute()
                                            .left(px(10. + dx))
                                            .top(px(3. + dy))
                                            .text_color(stroke_color)
                                            .whitespace_nowrap()
                                            .child(sample)
                                    }))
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
