//! Pure window placement geometry and multi-window playback arbitration helpers.

use gpui::{Bounds, Pixels, Size, WindowBounds, point, px, size};
use iris_api::workbench_view::{WORKBENCH_MIN_HEIGHT, WORKBENCH_MIN_WIDTH};
use iris_app::{InitialWindowMode, InitialWindowState, MIN_WINDOW_SIZE};

use crate::ui::WindowShell;

pub(super) const CASCADE_STEP_PX: f32 = 28.0;
const DISPLAY_MARGIN_X: f32 = 12.0;
const DISPLAY_MARGIN_Y: f32 = 24.0;

struct DisplayMarginClamp {
    size: Size<Pixels>,
    min_x: Pixels,
    min_y: Pixels,
    max_x: Pixels,
    max_y: Pixels,
}

fn clamp_size_in_display_margins(
    desired: Size<Pixels>,
    min_size: (f32, f32),
    display: Bounds<Pixels>,
) -> DisplayMarginClamp {
    let min_w = px(min_size.0);
    let min_h = px(min_size.1);
    let max_w = (display.size.width - px(DISPLAY_MARGIN_X * 2.)).max(min_w);
    let max_h = (display.size.height - px(DISPLAY_MARGIN_Y * 2.)).max(min_h);
    let clamped_size = size(
        desired.width.clamp(min_w, max_w),
        desired.height.clamp(min_h, max_h),
    );
    let min_x = display.origin.x + px(DISPLAY_MARGIN_X);
    let min_y = display.origin.y + px(DISPLAY_MARGIN_Y);
    let max_x = (display.origin.x + display.size.width - clamped_size.width - px(DISPLAY_MARGIN_X))
        .max(min_x);
    let max_y =
        (display.origin.y + display.size.height - clamped_size.height - px(DISPLAY_MARGIN_Y))
            .max(min_y);
    DisplayMarginClamp {
        size: clamped_size,
        min_x,
        min_y,
        max_x,
        max_y,
    }
}

pub(crate) fn centered_on_display(
    desired_size: Size<Pixels>,
    display: Option<Bounds<Pixels>>,
) -> Bounds<Pixels> {
    if let Some(d) = display {
        let (w, h) = crate::ui::state::clamp_centered_size_in_display(
            (
                f32::from(desired_size.width),
                f32::from(desired_size.height),
            ),
            f32::from(d.size.width),
            f32::from(d.size.height),
            false,
        );
        Bounds::centered_at(d.center(), size(px(w), px(h)))
    } else {
        Bounds::new(point(px(0.), px(0.)), desired_size)
    }
}

fn display_matches_candidate(d: Bounds<Pixels>, candidate: Bounds<Pixels>) -> bool {
    d.contains(&candidate.center())
        || crate::ui::state::rect_overlaps_display(
            WindowShell::bounds_to_window_rect(candidate),
            WindowShell::bounds_to_window_rect(d),
            f32::from(d.origin.y),
        )
}

pub(crate) fn resolve_window_placement<Id: Copy>(
    initial: InitialWindowState,
    displays: &[(Id, Bounds<Pixels>)],
    primary: Option<(Id, Bounds<Pixels>)>,
) -> (WindowBounds, Option<Id>) {
    let desired = size(px(initial.size.0), px(initial.size.1));
    let fallback_display = primary.or_else(|| displays.first().copied());
    let (bounds, display_id) = if let Some((x, y)) = initial.origin {
        let candidate = Bounds::new(point(px(x), px(y)), desired);
        let center = candidate.center();
        let matched = primary
            .filter(|&(_, d)| d.contains(&center))
            .or_else(|| displays.iter().copied().find(|&(_, d)| d.contains(&center)))
            .or_else(|| primary.filter(|&(_, d)| display_matches_candidate(d, candidate)))
            .or_else(|| {
                displays
                    .iter()
                    .copied()
                    .find(|&(_, d)| display_matches_candidate(d, candidate))
            });
        if let Some((id, d)) = matched {
            let clamped = crate::ui::state::clamp_rect_on_display(
                (x, y),
                initial.size,
                WindowShell::bounds_to_window_rect(d),
                0.,
            );
            (
                Bounds::new(
                    point(px(clamped.x), px(clamped.y)),
                    size(px(clamped.w), px(clamped.h)),
                ),
                Some(id),
            )
        } else {
            (
                centered_on_display(desired, fallback_display.map(|(_, b)| b)),
                fallback_display.map(|(id, _)| id),
            )
        }
    } else {
        (
            centered_on_display(desired, fallback_display.map(|(_, b)| b)),
            fallback_display.map(|(id, _)| id),
        )
    };

    let window_bounds = match initial.mode {
        InitialWindowMode::Fullscreen => WindowBounds::Fullscreen(bounds),
        InitialWindowMode::Maximized => WindowBounds::Maximized(bounds),
        InitialWindowMode::Windowed => WindowBounds::Windowed(bounds),
    };
    (window_bounds, display_id)
}

/// Computes cascaded windowed bounds (`+28px, +28px`) for a secondary window relative to
/// `anchor`, clamped inside `display` with top-left wrap-around when nearing the display edge.
pub(crate) fn cascade_window_bounds(
    anchor: Option<Bounds<Pixels>>,
    anchor_is_normal: bool,
    default_size: Size<Pixels>,
    display: Bounds<Pixels>,
) -> Bounds<Pixels> {
    let base = match anchor {
        Some(a) if anchor_is_normal => {
            let clamp = clamp_size_in_display_margins(a.size, MIN_WINDOW_SIZE, display);
            Bounds::new(a.origin, clamp.size)
        }
        _ => centered_on_display(default_size, Some(display)),
    };
    let clamp = clamp_size_in_display_margins(base.size, MIN_WINDOW_SIZE, display);
    let step = px(CASCADE_STEP_PX);
    let mut x = base.origin.x + step;
    let mut y = base.origin.y + step;
    if x > clamp.max_x || y > clamp.max_y {
        x = (clamp.min_x + step).min(clamp.max_x);
        y = (clamp.min_y + step).min(clamp.max_y);
    }
    Bounds::new(
        point(
            x.clamp(clamp.min_x, clamp.max_x),
            y.clamp(clamp.min_y, clamp.max_y),
        ),
        base.size,
    )
}

/// Computes bounded placement for a custom workbench auxiliary window, clamping its
/// requested size and origin strictly within visible display bounds.
pub(crate) fn clamp_auxiliary_window_bounds(
    desired: Size<Pixels>,
    parent_bounds: Option<Bounds<Pixels>>,
    display: Option<Bounds<Pixels>>,
) -> Bounds<Pixels> {
    let min_size = (WORKBENCH_MIN_WIDTH as f32, WORKBENCH_MIN_HEIGHT as f32);
    let Some(d) = display else {
        let w = desired.width.max(px(min_size.0));
        let h = desired.height.max(px(min_size.1));
        return Bounds::new(point(px(40.), px(40.)), size(w, h));
    };
    let clamp = clamp_size_in_display_margins(desired, min_size, d);
    let (raw_x, raw_y) = if let Some(parent) = parent_bounds {
        let right_x = parent.origin.x + parent.size.width + px(DISPLAY_MARGIN_X);
        if right_x <= clamp.max_x {
            (right_x, parent.origin.y)
        } else {
            let left_x = parent.origin.x - clamp.size.width - px(DISPLAY_MARGIN_X);
            if left_x >= clamp.min_x {
                (left_x, parent.origin.y)
            } else {
                (
                    parent.origin.x + px(CASCADE_STEP_PX),
                    parent.origin.y + px(CASCADE_STEP_PX),
                )
            }
        }
    } else {
        let centered = Bounds::centered_at(d.center(), clamp.size);
        (centered.origin.x, centered.origin.y)
    };
    Bounds::new(
        point(
            raw_x.clamp(clamp.min_x, clamp.max_x),
            raw_y.clamp(clamp.min_y, clamp.max_y),
        ),
        clamp.size,
    )
}

/// Arbitrates which window owns macOS system media keys & `MPNowPlayingInfoCenter`.
///
/// `candidates_mru` lists `(window_id, has_media, actively_playing)` in MRU focus order.
/// Priority:
/// 1. Focused/MRU window if actively playing
/// 2. Current owner if still alive and actively playing (focusing a photo/idle window won't steal)
/// 3. Any other actively playing window (in MRU order)
/// 4. Focused/MRU window if it holds paused video/audio
/// 5. Current owner if it still holds paused video/audio
/// 6. Any other window holding paused video/audio (in MRU order)
pub(crate) fn select_macos_now_playing_owner(
    current_owner: Option<u64>,
    candidates_mru: &[(u64, bool, bool)],
) -> Option<u64> {
    if let Some(&(id, true, true)) = candidates_mru.first() {
        return Some(id);
    }
    if let Some(owner) = current_owner
        && candidates_mru
            .iter()
            .any(|&(id, has_media, playing)| id == owner && has_media && playing)
    {
        return Some(owner);
    }
    if let Some(&(id, _, _)) = candidates_mru
        .iter()
        .find(|&&(_, has_media, playing)| has_media && playing)
    {
        return Some(id);
    }
    if let Some(&(id, true, _)) = candidates_mru.first() {
        return Some(id);
    }
    if let Some(owner) = current_owner
        && candidates_mru
            .iter()
            .any(|&(id, has_media, _)| id == owner && has_media)
    {
        return Some(owner);
    }
    candidates_mru
        .iter()
        .find(|&&(_, has_media, _)| has_media)
        .map(|&(id, _, _)| id)
}

/// Picks the newest claimant in chronological order that is still alive and
/// holds an active timed-media playback claim.
pub(super) fn resolve_playback_claim_winner(
    claimants: &[u64],
    mut still_claiming: impl FnMut(u64) -> bool,
) -> Option<u64> {
    claimants
        .iter()
        .rev()
        .copied()
        .find(|&id| still_claiming(id))
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, point, px, size};

    use super::{
        CASCADE_STEP_PX, cascade_window_bounds, clamp_auxiliary_window_bounds,
        resolve_playback_claim_winner, select_macos_now_playing_owner,
    };

    #[test]
    fn auxiliary_window_bounds_clamp_within_visible_display_and_min_size() {
        let display = Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(720.)));
        let parent = Bounds::new(point(px(100.), px(100.)), size(px(680.), px(360.)));

        // Fits cleanly to the right of parent when room is available.
        let lyrics =
            clamp_auxiliary_window_bounds(size(px(560.), px(160.)), Some(parent), Some(display));
        assert_eq!(lyrics.size, size(px(560.), px(160.)));
        assert!(lyrics.origin.x >= px(12.));
        assert!(lyrics.origin.x + lyrics.size.width <= px(1280. - 12.));
        assert!(lyrics.origin.y >= px(24.));
        assert!(lyrics.origin.y + lyrics.size.height <= px(720. - 24.));

        // Tiny requested size clamps up to WORKBENCH_MIN_WIDTH x WORKBENCH_MIN_HEIGHT (240x120).
        let tiny = clamp_auxiliary_window_bounds(size(px(80.), px(50.)), None, Some(display));
        assert_eq!(tiny.size, size(px(240.), px(120.)));

        // Oversized requested size clamps down inside visible display margins.
        let huge = clamp_auxiliary_window_bounds(size(px(2400.), px(1600.)), None, Some(display));
        assert_eq!(huge.size, size(px(1280. - 24.), px(720. - 48.)));
        assert_eq!(huge.origin, point(px(12.), px(24.)));
    }

    #[test]
    fn cascade_window_bounds_offsets_and_wraps_cleanly_within_display() {
        let display = Bounds::new(point(px(0.), px(0.)), size(px(1920.), px(1080.)));
        let default_sz = size(px(1280.), px(800.));

        // Normal anchor shifts by (+28, +28) preserving size.
        let anchor = Bounds::new(point(px(100.), px(80.)), size(px(1000.), px(640.)));
        let cascaded = cascade_window_bounds(Some(anchor), true, default_sz, display);
        assert_eq!(
            cascaded,
            Bounds::new(
                point(px(100. + CASCADE_STEP_PX), px(80. + CASCADE_STEP_PX)),
                size(px(1000.), px(640.))
            )
        );

        // Anchor near bottom-right edge wraps back to top-left cascade inset inside display.
        let edge_anchor = Bounds::new(point(px(910.), px(420.)), size(px(1000.), px(640.)));
        let wrapped = cascade_window_bounds(Some(edge_anchor), true, default_sz, display);
        assert_eq!(
            wrapped.origin,
            point(px(12. + CASCADE_STEP_PX), px(24. + CASCADE_STEP_PX))
        );
        assert_eq!(wrapped.size, size(px(1000.), px(640.)));

        // Fullscreen/maximized anchor (`anchor_is_normal = false`) cascades off centered default size.
        let fs_anchor = Bounds::new(point(px(0.), px(0.)), size(px(1920.), px(1080.)));
        let from_fs = cascade_window_bounds(Some(fs_anchor), false, default_sz, display);
        assert_eq!(from_fs.size, default_sz);
        assert!(from_fs.origin.x >= px(12.) && from_fs.origin.y >= px(24.));
    }

    #[test]
    fn macos_now_playing_arbitration_prefers_playing_and_hands_off_on_close() {
        // Window 1 playing, Window 2 focused but idle -> Window 1 keeps ownership.
        assert_eq!(
            select_macos_now_playing_owner(Some(1), &[(2, false, false), (1, true, true)]),
            Some(1)
        );
        // Window 2 focused and actively playing -> Window 2 takes ownership from Window 1.
        assert_eq!(
            select_macos_now_playing_owner(Some(1), &[(2, true, true), (1, true, true)]),
            Some(2)
        );
        // Window 2 closes (no longer in candidates) -> hands off cleanly to Window 1.
        assert_eq!(
            select_macos_now_playing_owner(Some(2), &[(1, true, true)]),
            Some(1)
        );
        // Both paused -> focused MRU window with media wins.
        assert_eq!(
            select_macos_now_playing_owner(Some(1), &[(2, true, false), (1, true, false)]),
            Some(2)
        );
        // No windows with media -> clears Now Playing.
        assert_eq!(
            select_macos_now_playing_owner(Some(1), &[(2, false, false)]),
            None
        );
        // Yielding focused Window 1 while background Window 2 claims playback hands off immediately.
        assert_eq!(
            select_macos_now_playing_owner(Some(1), &[(1, true, false), (2, true, true)]),
            Some(2)
        );
        // Focused photo window + transiently paused windows preserve newly claimed owner (Window 2).
        assert_eq!(
            select_macos_now_playing_owner(
                Some(2),
                &[(3, false, false), (1, true, false), (2, true, false)]
            ),
            Some(2)
        );
    }

    #[test]
    fn playback_claim_winner_prefers_newest_live_claimant_and_falls_back_on_stale() {
        // Single active claimant wins.
        assert_eq!(resolve_playback_claim_winner(&[1], |id| id == 1), Some(1));
        // Multiple claimants in the same turn: newest claimant wins so older never yields newer.
        assert_eq!(
            resolve_playback_claim_winner(&[1, 2], |id| id == 1 || id == 2),
            Some(2)
        );
        // If newest claimant paused/closed before flush, fall back cleanly to earlier live claimant.
        assert_eq!(
            resolve_playback_claim_winner(&[1, 2], |id| id == 1),
            Some(1)
        );
        // If no claimant still holds an active claim, yield nothing.
        assert_eq!(resolve_playback_claim_winner(&[1, 2], |_| false), None);
        assert_eq!(resolve_playback_claim_winner(&[], |_| true), None);
    }
}
