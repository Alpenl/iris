//! Pure, headless window fit-to-video and aspect-ratio resize geometry calculations.
//!
//! All coordinates are in logical points (`1 video pixel = 1 logical point`, matching
//! mpv's `hidpi-window-scale=yes`) except [`constrain_aspect_resize_rect`], which operates
//! directly on native physical pixel rectangles (`RECT` in Win32 `WM_SIZING`).

/// Minimum windowed size enforced by the host window (`480×300` logical points).
pub const MIN_WINDOW_SIZE: (f32, f32) = (480.0, 300.0);

/// Relative aspect-ratio deadband (`1.5%`) used to skip redundant Fit-to-Video resizes on
/// same-aspect adaptive bitrate switches (e.g. 720p ↔ 1080p ↔ 4K) or minor encoder crop variance.
pub const FIT_ASPECT_DEADBAND: f32 = 0.015;

/// Maximum fraction of display work-area height allowed when switching from a wider landscape
/// viewport to a portrait video under equal-area fitting.
const PORTRAIT_FIT_MAX_WORK_HEIGHT_RATIO: f32 = 0.75;

/// Minimum video viewport width guaranteed alongside an open docked sidebar
/// so Fit-to-Video never squeezes the media canvas below the docked sidebar floor.
const MIN_VIEWPORT_WITH_SIDEBAR_W: f32 = 220.0;

/// Returns `true` when both `(width, height)` pairs are positive finite dimensions and their
/// relative aspect-ratio difference `|cur_ar - vid_ar| / vid_ar.max(1e-6)` is within `tolerance`.
pub fn aspect_within_deadband(current: (f32, f32), video: (f32, f32), tolerance: f32) -> bool {
    if !current.0.is_finite()
        || !current.1.is_finite()
        || !video.0.is_finite()
        || !video.1.is_finite()
        || !tolerance.is_finite()
        || current.0 <= 0.0
        || current.1 <= 0.0
        || video.0 <= 0.0
        || video.1 <= 0.0
        || tolerance < 0.0
    {
        return false;
    }
    let cur_ar = current.0 / current.1;
    let vid_ar = video.0 / video.1;
    (cur_ar - vid_ar).abs() / vid_ar.max(1e-6) <= tolerance
}

/// Usable display work area in logical points (excluding menu bar / Dock / taskbar).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorkRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Target window rectangle in logical points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FitWindowRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Anchoring mode when placing a newly fitted window inside a display's [`WorkRect`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WindowFitAnchor {
    /// Preserve the current window's center point, clamping to the display work area.
    KeepCenter(FitWindowRect),
    /// Center the fitted window inside the display work area (e.g. `Enter` Default Centered).
    CenterInWorkArea,
}

/// Interactive window resize edge / corner (maps 1:1 to Win32 `WMSZ_*` constants).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResizeEdge {
    Left,
    Right,
    Top,
    TopLeft,
    TopRight,
    Bottom,
    BottomLeft,
    BottomRight,
}

impl ResizeEdge {
    /// Converts a Win32 `WM_SIZING` `wParam` (`WMSZ_LEFT = 1` .. `WMSZ_BOTTOMRIGHT = 8`).
    pub const fn from_win32_wmsz(edge: u32) -> Option<Self> {
        match edge {
            1 => Some(Self::Left),
            2 => Some(Self::Right),
            3 => Some(Self::Top),
            4 => Some(Self::TopLeft),
            5 => Some(Self::TopRight),
            6 => Some(Self::Bottom),
            7 => Some(Self::BottomLeft),
            8 => Some(Self::BottomRight),
            _ => None,
        }
    }
}

/// Computes the effective displayed video dimensions `(width, height)` in logical points
/// from mpv's `video-out-params/dw`, `video-out-params/dh`, and `video-out-params/rotate`.
/// Swaps width and height for `90°` / `270°` rotations.
pub fn effective_video_display_size(raw_size: (i64, i64), rotation_deg: i64) -> Option<(f32, f32)> {
    let (raw_w, raw_h) = raw_size;
    if raw_w <= 0 || raw_h <= 0 {
        return None;
    }
    let (w, h) = (raw_w as f32, raw_h as f32);
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    if rotation_deg.rem_euclid(180) == 90 {
        Some((h, w))
    } else {
        Some((w, h))
    }
}

fn sanitize_chrome(chrome: (f32, f32)) -> (f32, f32) {
    let cw = if chrome.0.is_finite() {
        chrome.0.max(0.0)
    } else {
        0.0
    };
    let ch = if chrome.1.is_finite() {
        chrome.1.max(0.0)
    } else {
        0.0
    };
    (cw, ch)
}

fn sanitize_min_window(min_window: (f32, f32)) -> (f32, f32) {
    let mw = if min_window.0.is_finite() && min_window.0 > 0.0 {
        min_window.0
    } else {
        MIN_WINDOW_SIZE.0
    };
    let mh = if min_window.1.is_finite() && min_window.1 > 0.0 {
        min_window.1
    } else {
        MIN_WINDOW_SIZE.1
    };
    (mw, mh)
}

/// Rounds a floating-point viewport `(vw, vh)` to integer logical points inside
/// `[min_vw..=max_vw] × [min_vh..=max_vh]` minimizing aspect-ratio deviation in points.
fn round_viewport_preserving_aspect(
    vw: f32,
    vh: f32,
    aspect: f32,
    min_vw: f32,
    max_vw: f32,
    min_vh: f32,
    max_vh: f32,
) -> (f32, f32) {
    let lo_w = min_vw.min(max_vw);
    let lo_h = min_vh.min(max_vh);

    let w1 = vw.round().clamp(lo_w, max_vw);
    let h1 = (w1 / aspect).round().clamp(lo_h, max_vh);

    let h2 = vh.round().clamp(lo_h, max_vh);
    let w2 = (h2 * aspect).round().clamp(lo_w, max_vw);

    let err = |w: f32, h: f32| (w - h * aspect).abs().max((h - w / aspect).abs());
    let e1 = err(w1, h1);
    let e2 = err(w2, h2);
    if (e1 - e2).abs() <= 1e-4 {
        let d1 = (w1 - vw).abs() + (h1 - vh).abs();
        let d2 = (w2 - vw).abs() + (h2 - vh).abs();
        if d1 <= d2 { (w1, h1) } else { (w2, h2) }
    } else if e1 < e2 {
        (w1, h1)
    } else {
        (w2, h2)
    }
}

/// Computes the fitted video viewport dimensions `(vw, vh)` in logical points for `video`,
/// accounting for non-video `chrome = (sidebar_w, titlebar_plus_dock_h)`, `work` area ceiling,
/// and `min_window` floor.
///
/// When `desired_video` is `None`, starts from `1:1` video logical pixels (`video`).
/// When `desired_video` is `Some((cur_vw, cur_vh))`, preserves the user's current video area
/// while adapting cleanly to `video`'s aspect ratio (zero jump for same-aspect videos).
pub fn fit_video_viewport_size(
    video: (f32, f32),
    desired_video: Option<(f32, f32)>,
    chrome: (f32, f32),
    work: WorkRect,
    min_window: (f32, f32),
) -> (f32, f32) {
    let (chrome_w, chrome_h) = sanitize_chrome(chrome);
    let (min_win_w, min_win_h) = sanitize_min_window(min_window);
    let work_w = if work.w.is_finite() && work.w > 0.0 {
        work.w
    } else {
        min_win_w
    };
    let work_h = if work.h.is_finite() && work.h > 0.0 {
        work.h
    } else {
        min_win_h
    };
    let aspect = if video.0.is_finite() && video.1.is_finite() && video.0 > 0.0 && video.1 > 0.0 {
        video.0 / video.1
    } else {
        16.0 / 9.0
    };

    let max_vw = (work_w - chrome_w).max(1.0);
    let max_vh = (work_h - chrome_h).max(1.0);
    let mut min_vw = (min_win_w - chrome_w).max(1.0);
    if chrome_w > 0.5 {
        min_vw = min_vw.max(MIN_VIEWPORT_WITH_SIDEBAR_W);
    }
    let min_vh = (min_win_h - chrome_h).max(1.0);

    let (mut vw, mut vh) = match desired_video {
        Some((cur_w, cur_h))
            if cur_w.is_finite() && cur_h.is_finite() && cur_w > 1.0 && cur_h > 1.0 =>
        {
            let area = cur_w * cur_h;
            let mut w = (area * aspect).sqrt();
            let mut h = (area / aspect).sqrt();
            // When switching from a wider landscape viewport to a portrait video (e.g. 16:9 -> 9:16),
            // cap vertical growth to `cur_h.max(work_h * 0.75 - chrome_h)` so the window does not
            // shoot across the full monitor height while still preserving exact video aspect.
            if aspect < 1.0 && cur_w > cur_h {
                let cap_h =
                    cur_h.max((work_h * PORTRAIT_FIT_MAX_WORK_HEIGHT_RATIO - chrome_h).max(1.0));
                if h > cap_h {
                    h = cap_h;
                    w = h * aspect;
                }
            }
            (w, h)
        }
        _ => (video.0.max(1.0), video.1.max(1.0)),
    };

    // Proportionally shrink to fit within the screen work area.
    let down = (max_vw / vw).min(max_vh / vh).min(1.0);
    vw *= down;
    vh *= down;

    // Proportionally grow to satisfy minimum window dimensions.
    let up = (min_vw / vw).max(min_vh / vh).max(1.0);
    vw *= up;
    vh *= up;

    // Extreme aspect ratios (e.g. 32:9 or 9:16 on a short screen) cannot simultaneously satisfy
    // exact aspect ratio, min_window, and work_area; clamp safely within both constraints.
    if vw > max_vw || vh > max_vh {
        vw = vw.clamp(min_vw.min(max_vw), max_vw);
        vh = vh.clamp(min_vh.min(max_vh), max_vh);
    }

    round_viewport_preserving_aspect(vw, vh, aspect, min_vw, max_vw, min_vh, max_vh)
}

/// Computes the full target window [`FitWindowRect`] fitted to `video` with non-video `chrome`
/// insets, positioned via `anchor` and clamped strictly inside `work`.
pub fn compute_fitted_window_rect(
    video: (f32, f32),
    desired_video: Option<(f32, f32)>,
    chrome: (f32, f32),
    work: WorkRect,
    min_window: (f32, f32),
    anchor: WindowFitAnchor,
) -> FitWindowRect {
    let (chrome_w, chrome_h) = sanitize_chrome(chrome);
    let (min_win_w, min_win_h) = sanitize_min_window(min_window);
    let (vw, vh) =
        fit_video_viewport_size(video, desired_video, (chrome_w, chrome_h), work, min_window);
    let w = (vw + chrome_w).max(min_win_w);
    let h = (vh + chrome_h).max(min_win_h);

    let max_x = (work.x + work.w - w).max(work.x);
    let max_y = (work.y + work.h - h).max(work.y);
    let (x, y) = match anchor {
        WindowFitAnchor::KeepCenter(cur) => {
            let cx = cur.x + cur.w * 0.5;
            let cy = cur.y + cur.h * 0.5;
            (
                (cx - w * 0.5).clamp(work.x, max_x),
                (cy - h * 0.5).clamp(work.y, max_y),
            )
        }
        WindowFitAnchor::CenterInWorkArea => (
            (work.x + (work.w - w) * 0.5).clamp(work.x, max_x),
            (work.y + (work.h - h) * 0.5).clamp(work.y, max_y),
        ),
    };
    FitWindowRect { x, y, w, h }
}

/// Option-A sidebar width transition: widens or narrows the OS window by `next_sidebar_w - prev_sidebar_w`
/// to keep the video viewport unchanged and free of black bars, anchoring the video in place on the
/// screen. If widening would exceed `work.w`, scales the video viewport down proportionally to fit
/// with zero black bars.
#[allow(clippy::too_many_arguments)]
pub fn compute_sidebar_adjusted_window_rect(
    current: FitWindowRect,
    video: (f32, f32),
    prev_sidebar_w: f32,
    next_sidebar_w: f32,
    sidebar_on_left: bool,
    chrome_h: f32,
    work: WorkRect,
    min_window: (f32, f32),
) -> FitWindowRect {
    let prev_sw = if prev_sidebar_w.is_finite() {
        prev_sidebar_w.max(0.0)
    } else {
        0.0
    };
    let next_sw = if next_sidebar_w.is_finite() {
        next_sidebar_w.max(0.0)
    } else {
        0.0
    };
    let ch = if chrome_h.is_finite() {
        chrome_h.max(0.0)
    } else {
        0.0
    };
    let (min_win_w, min_win_h) = sanitize_min_window(min_window);
    let cur_vw = (current.w - prev_sw).max(1.0);
    let cur_vh = (current.h - ch).max(1.0);
    let (new_vw, new_vh) = fit_video_viewport_size(
        video,
        Some((cur_vw, cur_vh)),
        (next_sw, ch),
        work,
        min_window,
    );
    let w = (new_vw + next_sw).max(min_win_w);
    let h = (new_vh + ch).max(min_win_h);

    let max_x = (work.x + work.w - w).max(work.x);
    let max_y = (work.y + work.h - h).max(work.y);
    let desired_x = if sidebar_on_left {
        // Keep the video's left screen edge (`current.x + prev_sw`) stationary.
        current.x + prev_sw - next_sw
    } else {
        current.x
    };
    let desired_y = current.y + (current.h - h) * 0.5;
    FitWindowRect {
        x: desired_x.clamp(work.x, max_x),
        y: desired_y.clamp(work.y, max_y),
        w,
        h,
    }
}

/// Constrains a native outer window rectangle `(left, top, right, bottom)` in physical pixels
/// during an interactive drag resize (`WM_SIZING`) so the inner video viewport preserves `aspect`
/// after accounting for non-client window frame borders `nc_px` and non-video host `chrome_px`.
pub fn constrain_aspect_resize_rect(
    rect: (i32, i32, i32, i32),
    edge: ResizeEdge,
    aspect: f32,
    chrome_px: (i32, i32),
    nc_px: (i32, i32),
    min_outer_px: (i32, i32),
) -> (i32, i32, i32, i32) {
    if !aspect.is_finite() || aspect <= 0.0 {
        return rect;
    }
    let (mut left, mut top, mut right, mut bottom) = rect;
    let extra_w = nc_px.0.max(0).saturating_add(chrome_px.0.max(0));
    let extra_h = nc_px.1.max(0).saturating_add(chrome_px.1.max(0));
    let min_w = min_outer_px.0.max(extra_w.saturating_add(1));
    let min_h = min_outer_px.1.max(extra_h.saturating_add(1));

    let height_for_width = |w: i32| -> i32 {
        let vw = (w - extra_w).max(1) as f32;
        ((vw / aspect).round() as i32)
            .max(1)
            .saturating_add(extra_h)
    };
    let width_for_height = |h: i32| -> i32 {
        let vh = (h - extra_h).max(1) as f32;
        ((vh * aspect).round() as i32)
            .max(1)
            .saturating_add(extra_w)
    };

    let raw_w = right.saturating_sub(left);
    let raw_h = bottom.saturating_sub(top);

    match edge {
        ResizeEdge::Left | ResizeEdge::Right => {
            let mut w = raw_w.max(min_w);
            let mut h = height_for_width(w);
            if h < min_h {
                h = min_h;
                w = width_for_height(h).max(min_w);
            }
            if edge == ResizeEdge::Left {
                left = right.saturating_sub(w);
            } else {
                right = left.saturating_add(w);
            }
            bottom = top.saturating_add(h);
        }
        ResizeEdge::Top | ResizeEdge::Bottom => {
            let mut h = raw_h.max(min_h);
            let mut w = width_for_height(h);
            if w < min_w {
                w = min_w;
                h = height_for_width(w).max(min_h);
            }
            if edge == ResizeEdge::Top {
                top = bottom.saturating_sub(h);
            } else {
                bottom = top.saturating_add(h);
            }
            right = left.saturating_add(w);
        }
        ResizeEdge::TopLeft
        | ResizeEdge::TopRight
        | ResizeEdge::BottomLeft
        | ResizeEdge::BottomRight => {
            let mut w = raw_w.max(min_w);
            let mut h = height_for_width(w);
            if h < min_h {
                h = min_h;
                w = width_for_height(h).max(min_w);
            }
            match edge {
                ResizeEdge::TopLeft => {
                    left = right.saturating_sub(w);
                    top = bottom.saturating_sub(h);
                }
                ResizeEdge::TopRight => {
                    right = left.saturating_add(w);
                    top = bottom.saturating_sub(h);
                }
                ResizeEdge::BottomLeft => {
                    left = right.saturating_sub(w);
                    bottom = top.saturating_add(h);
                }
                ResizeEdge::BottomRight => {
                    right = left.saturating_add(w);
                    bottom = top.saturating_add(h);
                }
                _ => {}
            }
        }
    }

    (left, top, right, bottom)
}

#[cfg(test)]
mod tests {
    use super::{
        FIT_ASPECT_DEADBAND, FitWindowRect, MIN_WINDOW_SIZE, ResizeEdge, WindowFitAnchor, WorkRect,
        aspect_within_deadband, compute_fitted_window_rect, compute_sidebar_adjusted_window_rect,
        constrain_aspect_resize_rect, effective_video_display_size, fit_video_viewport_size,
    };

    fn assert_aspect_within_1pt(vw: f32, vh: f32, video: (f32, f32)) {
        let aspect = video.0 / video.1;
        let err_w = (vw - vh * aspect).abs();
        let err_h = (vh - vw / aspect).abs();
        assert!(
            err_w <= 1.0 && err_h <= 1.0,
            "viewport {vw}x{vh} drifted from aspect {aspect:.4} (err_w={err_w:.3}, err_h={err_h:.3})"
        );
    }

    #[test]
    fn effective_video_size_swaps_on_90_and_270_and_rejects_invalid() {
        assert_eq!(
            effective_video_display_size((1920, 1080), 0),
            Some((1920.0, 1080.0))
        );
        assert_eq!(
            effective_video_display_size((1920, 1080), 180),
            Some((1920.0, 1080.0))
        );
        assert_eq!(
            effective_video_display_size((1920, 1080), 90),
            Some((1080.0, 1920.0))
        );
        assert_eq!(
            effective_video_display_size((1920, 1080), 270),
            Some((1080.0, 1920.0))
        );
        assert_eq!(
            effective_video_display_size((1920, 1080), -90),
            Some((1080.0, 1920.0))
        );
        assert_eq!(effective_video_display_size((0, 1080), 0), None);
        assert_eq!(effective_video_display_size((1920, -1), 0), None);
    }

    #[test]
    fn fit_covers_16_9_4_3_9_16_hidpi_screen_cap_and_min_size() {
        let macbook = WorkRect {
            x: 0.0,
            y: 37.0,
            w: 1440.0,
            h: 830.0,
        };
        let fhd = WorkRect {
            x: 0.0,
            y: 0.0,
            w: 1920.0,
            h: 1040.0,
        };

        // 1. 1280x720 (16:9) fits 1:1 in logical points (HiDPI 1px = 1pt).
        let (w, h) =
            fit_video_viewport_size((1280.0, 720.0), None, (0.0, 0.0), macbook, MIN_WINDOW_SIZE);
        assert_eq!((w, h), (1280.0, 720.0));
        assert_aspect_within_1pt(w, h, (1280.0, 720.0));

        // 2. 1920x1080 (16:9) on 1440x830 scales down proportionally to 1440x810.
        let (w, h) =
            fit_video_viewport_size((1920.0, 1080.0), None, (0.0, 0.0), macbook, MIN_WINDOW_SIZE);
        assert_eq!((w, h), (1440.0, 810.0));
        assert_aspect_within_1pt(w, h, (1920.0, 1080.0));

        // 3. 1440x1080 (4:3) on 1440x830 scales down to 1107x830 within 1pt aspect error.
        let (w, h) =
            fit_video_viewport_size((1440.0, 1080.0), None, (0.0, 0.0), macbook, MIN_WINDOW_SIZE);
        assert_eq!(h, 830.0);
        assert!(w <= macbook.w);
        assert_aspect_within_1pt(w, h, (1440.0, 1080.0));

        // 4. 1080x1920 (9:16 portrait / rotated) on 1920x1040 scales cleanly to 585x1040.
        let rotated = effective_video_display_size((1920, 1080), 90).unwrap();
        let (w, h) = fit_video_viewport_size(rotated, None, (0.0, 0.0), fhd, MIN_WINDOW_SIZE);
        assert_eq!((w, h), (585.0, 1040.0));
        assert_aspect_within_1pt(w, h, rotated);

        // 5. Tiny 320x180 (16:9) scales up to meet 480x300 min window while preserving 16:9 -> 533x300.
        let (w, h) =
            fit_video_viewport_size((320.0, 180.0), None, (0.0, 0.0), fhd, MIN_WINDOW_SIZE);
        assert!(w >= MIN_WINDOW_SIZE.0 && h >= MIN_WINDOW_SIZE.1);
        assert_aspect_within_1pt(w, h, (320.0, 180.0));

        // 6. Extreme 32:9 on 1440x830 stays safely inside work area and >= min window.
        let (w, h) =
            fit_video_viewport_size((3840.0, 1080.0), None, (0.0, 0.0), macbook, MIN_WINDOW_SIZE);
        assert!(w >= MIN_WINDOW_SIZE.0 && w <= macbook.w);
        assert!(h >= MIN_WINDOW_SIZE.1 && h <= macbook.h);
    }

    #[test]
    fn compute_fitted_rect_preserves_center_and_user_resized_scale() {
        let work = WorkRect {
            x: 0.0,
            y: 25.0,
            w: 1920.0,
            h: 1055.0,
        };
        let current = FitWindowRect {
            x: 320.0,
            y: 140.0,
            w: 1280.0,
            h: 800.0,
        };
        // Center of current is (960, 540); fitting 1280x720 keeps center at (960, 540).
        let fitted = compute_fitted_window_rect(
            (1280.0, 720.0),
            None,
            (0.0, 0.0),
            work,
            MIN_WINDOW_SIZE,
            WindowFitAnchor::KeepCenter(current),
        );
        assert_eq!(
            fitted,
            FitWindowRect {
                x: 320.0,
                y: 180.0,
                w: 1280.0,
                h: 720.0,
            }
        );

        // Switching between two 16:9 videos after user resized to 960x540 produces zero jump.
        let same_aspect = fit_video_viewport_size(
            (3840.0, 2160.0),
            Some((960.0, 540.0)),
            (0.0, 0.0),
            work,
            MIN_WINDOW_SIZE,
        );
        assert_eq!(same_aspect, (960.0, 540.0));

        // Display-centered mode centers inside work area (respecting top menu bar inset).
        let centered = compute_fitted_window_rect(
            (1280.0, 720.0),
            None,
            (0.0, 0.0),
            work,
            MIN_WINDOW_SIZE,
            WindowFitAnchor::CenterInWorkArea,
        );
        assert_eq!(centered.x, 320.0);
        assert!((centered.y - (25.0 + (1055.0 - 720.0) * 0.5)).abs() < 0.01);
        assert_eq!((centered.w, centered.h), (1280.0, 720.0));
    }

    #[test]
    fn sidebar_toggle_option_a_widens_window_and_clamps_proportionally_on_overflow() {
        let fhd = WorkRect {
            x: 0.0,
            y: 0.0,
            w: 1920.0,
            h: 1040.0,
        };
        let initial = FitWindowRect {
            x: 320.0,
            y: 160.0,
            w: 1280.0,
            h: 720.0,
        };
        // Opening a 288pt left sidebar widens window to 1568x720 and shifts left by 288pt so video stays anchored.
        let expanded_left = compute_sidebar_adjusted_window_rect(
            initial,
            (1920.0, 1080.0),
            0.0,
            288.0,
            true,
            0.0,
            fhd,
            MIN_WINDOW_SIZE,
        );
        assert_eq!(
            expanded_left,
            FitWindowRect {
                x: 32.0,
                y: 160.0,
                w: 1568.0,
                h: 720.0,
            }
        );
        // Closing it restores the exact initial rectangle.
        let collapsed_left = compute_sidebar_adjusted_window_rect(
            expanded_left,
            (1920.0, 1080.0),
            288.0,
            0.0,
            true,
            0.0,
            fhd,
            MIN_WINDOW_SIZE,
        );
        assert_eq!(collapsed_left, initial);

        // Right-side sidebar keeps `x` anchored and grows rightward.
        let expanded_right = compute_sidebar_adjusted_window_rect(
            initial,
            (1920.0, 1080.0),
            0.0,
            288.0,
            false,
            0.0,
            fhd,
            MIN_WINDOW_SIZE,
        );
        assert_eq!(expanded_right.x, 320.0);
        assert_eq!((expanded_right.w, expanded_right.h), (1568.0, 720.0));

        // On a 1440pt screen, 1280 + 288 > 1440 -> clamps to 1440 width and scales video down to 1152x648 (zero black bars!).
        let laptop = WorkRect {
            x: 0.0,
            y: 37.0,
            w: 1440.0,
            h: 830.0,
        };
        let overflow = compute_sidebar_adjusted_window_rect(
            FitWindowRect {
                x: 80.0,
                y: 90.0,
                w: 1280.0,
                h: 720.0,
            },
            (1920.0, 1080.0),
            0.0,
            288.0,
            true,
            0.0,
            laptop,
            MIN_WINDOW_SIZE,
        );
        assert_eq!(overflow.w, 1440.0);
        assert_eq!(overflow.h, 648.0);
        assert_aspect_within_1pt(overflow.w - 288.0, overflow.h, (1920.0, 1080.0));

        // Issue #176 geometry (1470pt screen, 420pt right sidebar):
        // - 852x480 has room to widen to 1272x480 (video rect stays 852x480 on open & close).
        // - 1280x720 overflows on open (shrinks to 1050x591 video inside 1470x591 window),
        //   then narrows to 1051x591 (closest 16:9 rounding) when closing.
        let mbp = WorkRect {
            x: 0.0,
            y: 34.0,
            w: 1470.0,
            h: 846.0,
        };
        let small = FitWindowRect {
            x: 100.0,
            y: 120.0,
            w: 852.0,
            h: 480.0,
        };
        let small_open = compute_sidebar_adjusted_window_rect(
            small,
            (852.0, 480.0),
            0.0,
            420.0,
            false,
            0.0,
            mbp,
            MIN_WINDOW_SIZE,
        );
        assert_eq!(
            (small_open.x, small_open.w, small_open.h),
            (100.0, 1272.0, 480.0)
        );
        let small_close = compute_sidebar_adjusted_window_rect(
            small_open,
            (852.0, 480.0),
            420.0,
            0.0,
            false,
            0.0,
            mbp,
            MIN_WINDOW_SIZE,
        );
        assert_eq!(small_close, small);

        let large = FitWindowRect {
            x: 95.0,
            y: 97.0,
            w: 1280.0,
            h: 720.0,
        };
        let large_open = compute_sidebar_adjusted_window_rect(
            large,
            (1920.0, 1080.0),
            0.0,
            420.0,
            false,
            0.0,
            mbp,
            MIN_WINDOW_SIZE,
        );
        assert_eq!((large_open.w, large_open.h), (1470.0, 591.0));
        let large_close = compute_sidebar_adjusted_window_rect(
            large_open,
            (1920.0, 1080.0),
            420.0,
            0.0,
            false,
            0.0,
            mbp,
            MIN_WINDOW_SIZE,
        );
        assert_eq!((large_close.w, large_close.h), (1051.0, 591.0));
        assert_aspect_within_1pt(large_close.w, large_close.h, (1920.0, 1080.0));
    }

    #[test]
    fn constrain_aspect_resize_preserves_video_ratio_across_all_8_edges_with_chrome_and_nc() {
        let aspect = 16.0 / 9.0;
        let nc = (16, 8);
        let chrome = (288, 72); // sidebar + docked titlebar + docked dock
        let min_outer = (480 + nc.0, 300 + nc.1);
        let base = (
            100,
            100,
            100 + 1280 + chrome.0 + nc.0,
            100 + 720 + chrome.1 + nc.1,
        );

        let cases = [
            (ResizeEdge::Right, (base.0, base.1, base.2 - 160, base.3)),
            (ResizeEdge::Left, (base.0 + 160, base.1, base.2, base.3)),
            (ResizeEdge::Bottom, (base.0, base.1, base.2, base.3 - 90)),
            (ResizeEdge::Top, (base.0, base.1 + 90, base.2, base.3)),
            (
                ResizeEdge::BottomRight,
                (base.0, base.1, base.2 - 160, base.3 - 40),
            ),
            (
                ResizeEdge::BottomLeft,
                (base.0 + 160, base.1, base.2, base.3 - 40),
            ),
            (
                ResizeEdge::TopRight,
                (base.0, base.1 + 40, base.2 - 160, base.3),
            ),
            (
                ResizeEdge::TopLeft,
                (base.0 + 160, base.1 + 40, base.2, base.3),
            ),
        ];

        for (edge, dragged) in cases {
            let out = constrain_aspect_resize_rect(dragged, edge, aspect, chrome, nc, min_outer);
            let vw = (out.2 - out.0 - nc.0 - chrome.0) as f32;
            let vh = (out.3 - out.1 - nc.1 - chrome.1) as f32;
            assert!(out.2 - out.0 >= min_outer.0, "{edge:?} violated min_w");
            assert!(out.3 - out.1 >= min_outer.1, "{edge:?} violated min_h");
            assert_aspect_within_1pt(vw, vh, (16.0, 9.0));
            // Verify opposite anchor edge remained fixed.
            match edge {
                ResizeEdge::Left => assert_eq!(out.2, dragged.2),
                ResizeEdge::Right => assert_eq!(out.0, dragged.0),
                ResizeEdge::Top => assert_eq!(out.3, dragged.3),
                ResizeEdge::Bottom => assert_eq!(out.1, dragged.1),
                ResizeEdge::TopLeft => assert_eq!((out.2, out.3), (dragged.2, dragged.3)),
                ResizeEdge::TopRight => assert_eq!((out.0, out.3), (dragged.0, dragged.3)),
                ResizeEdge::BottomLeft => assert_eq!((out.2, out.1), (dragged.2, dragged.1)),
                ResizeEdge::BottomRight => assert_eq!((out.0, out.1), (dragged.0, dragged.1)),
            }
        }
    }

    #[test]
    fn aspect_within_deadband_handles_dash_switches_minor_crop_and_invalid_inputs() {
        // Same-aspect adaptive bitrate switches (720p <-> 1080p <-> 4K) stay inside deadband.
        assert!(aspect_within_deadband(
            (1280.0, 720.0),
            (1920.0, 1080.0),
            FIT_ASPECT_DEADBAND
        ));
        assert!(aspect_within_deadband(
            (1280.0, 720.0),
            (3840.0, 2160.0),
            FIT_ASPECT_DEADBAND
        ));
        // Minor encoder crop variance (~0.75% AR diff) stays inside 1.5% deadband.
        assert!(aspect_within_deadband(
            (1280.0, 720.0),
            (1920.0, 1072.0),
            FIT_ASPECT_DEADBAND
        ));
        // Distinct aspect ratios (4:3, 21:9, 9:16) exceed the deadband.
        assert!(!aspect_within_deadband(
            (1280.0, 720.0),
            (1440.0, 1080.0),
            FIT_ASPECT_DEADBAND
        ));
        assert!(!aspect_within_deadband(
            (1280.0, 720.0),
            (1920.0, 816.0),
            FIT_ASPECT_DEADBAND
        ));
        assert!(!aspect_within_deadband(
            (1280.0, 720.0),
            (1080.0, 1920.0),
            FIT_ASPECT_DEADBAND
        ));
        // Zero, negative, or non-finite dimensions / tolerance return false safely.
        assert!(!aspect_within_deadband(
            (0.0, 720.0),
            (1920.0, 1080.0),
            FIT_ASPECT_DEADBAND
        ));
        assert!(!aspect_within_deadband(
            (1280.0, 720.0),
            (1920.0, -1080.0),
            FIT_ASPECT_DEADBAND
        ));
        assert!(!aspect_within_deadband(
            (f32::NAN, 720.0),
            (1920.0, 1080.0),
            FIT_ASPECT_DEADBAND
        ));
        assert!(!aspect_within_deadband(
            (1280.0, 720.0),
            (1920.0, 1080.0),
            -0.01
        ));
    }

    #[test]
    fn landscape_to_portrait_fit_caps_vertical_growth_while_preserving_aspect() {
        let qhd = WorkRect {
            x: 0.0,
            y: 0.0,
            w: 2560.0,
            h: 1400.0,
        };
        let fhd = WorkRect {
            x: 0.0,
            y: 0.0,
            w: 1920.0,
            h: 1040.0,
        };

        // 1. QHD: 1600x900 landscape -> 9:16 portrait caps height near work.h * 0.75 = 1050
        //    (not 1400); `round_viewport_preserving_aspect` picks 591x1051 (0.33pt AR error vs 0.67pt).
        let (w, h) = fit_video_viewport_size(
            (1080.0, 1920.0),
            Some((1600.0, 900.0)),
            (0.0, 0.0),
            qhd,
            MIN_WINDOW_SIZE,
        );
        assert_eq!((w, h), (591.0, 1051.0));
        assert_aspect_within_1pt(w, h, (1080.0, 1920.0));

        // 2. FHD: 1280x720 landscape -> 3:4 portrait caps height at work.h * 0.75 = 780 (not 1040).
        let (w, h) = fit_video_viewport_size(
            (1080.0, 1440.0),
            Some((1280.0, 720.0)),
            (0.0, 0.0),
            fhd,
            MIN_WINDOW_SIZE,
        );
        assert_eq!((w, h), (585.0, 780.0));
        assert_aspect_within_1pt(w, h, (1080.0, 1440.0));

        // 3. Docked titlebar chrome_h (36pt) is subtracted so total window height stays <= 75% work.h.
        let (w_tb, h_tb) = fit_video_viewport_size(
            (1080.0, 1440.0),
            Some((1280.0, 720.0)),
            (0.0, 36.0),
            fhd,
            MIN_WINDOW_SIZE,
        );
        assert_eq!(h_tb, 744.0);
        assert_eq!(h_tb + 36.0, 780.0);
        assert_aspect_within_1pt(w_tb, h_tb, (1080.0, 1440.0));

        // 4. If user's landscape viewport was already taller than 75% work.h, cap preserves desired_h.
        let (w_tall, h_tall) = fit_video_viewport_size(
            (1080.0, 1440.0),
            Some((1600.0, 900.0)),
            (0.0, 0.0),
            fhd,
            MIN_WINDOW_SIZE,
        );
        assert_eq!((w_tall, h_tall), (675.0, 900.0));
        assert_aspect_within_1pt(w_tall, h_tall, (1080.0, 1440.0));

        // 5. Already-portrait desired_video is NOT shrunk by the landscape->portrait cap.
        let (w_p, h_p) = fit_video_viewport_size(
            (1080.0, 1920.0),
            Some((675.0, 1200.0)),
            (0.0, 0.0),
            qhd,
            MIN_WINDOW_SIZE,
        );
        assert_eq!((w_p, h_p), (675.0, 1200.0));
        assert_aspect_within_1pt(w_p, h_p, (1080.0, 1920.0));
    }
}
