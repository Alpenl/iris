//! Pure window placement geometry and multi-window playback arbitration helpers.

use gpui::{Bounds, Pixels, Point, Size, WindowBounds, point, px, size};
use iris_api::workbench_view::{WORKBENCH_MIN_HEIGHT, WORKBENCH_MIN_WIDTH};
use iris_app::{FitWindowRect, InitialWindowMode, InitialWindowState, MIN_WINDOW_SIZE};

use crate::ui::state::{bounds_to_window_rect, clamp_rect_on_display, rect_overlaps_display};

pub(super) const CASCADE_STEP_PX: f32 = 28.0;
pub(super) const WORKBENCH_MIN_SIZE: Size<Pixels> = size(
    px(WORKBENCH_MIN_WIDTH as f32),
    px(WORKBENCH_MIN_HEIGHT as f32),
);
const DISPLAY_MARGIN_X: f32 = 12.0;
const DISPLAY_MARGIN_Y: f32 = 24.0;

struct DisplayMarginClamp {
    size: Size<Pixels>,
    min: Point<Pixels>,
    max: Point<Pixels>,
}

impl DisplayMarginClamp {
    fn place(&self, origin: Point<Pixels>) -> Bounds<Pixels> {
        Bounds::new(origin.clamp(&self.min, &self.max), self.size)
    }
}

fn clamp_size_in_display_margins(
    desired: Size<Pixels>,
    minimum: Size<Pixels>,
    display: Bounds<Pixels>,
) -> DisplayMarginClamp {
    let margin = size(px(DISPLAY_MARGIN_X), px(DISPLAY_MARGIN_Y));
    let available = display.size - margin - margin;
    let size = desired.min(&available).max(&minimum);
    // Give up padding before pushing a minimum-sized window off the work area.
    let extra = (display.size - size).max(&Size::default());
    let inset = extra.center().min(&margin.into());
    let min = display.origin + inset;
    let max = (display.origin + Point::from(extra) - inset).max(&min);
    DisplayMarginClamp { size, min, max }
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

/// During a display transition GPUI can briefly report an empty or non-finite
/// work area. It cannot be used as the range of a floating-point clamp.
pub(super) fn usable_display<Id>((_, area): &(Id, Bounds<Pixels>)) -> bool {
    area.size.width > px(0.)
        && area.size.height > px(0.)
        && [area.left(), area.top(), area.right(), area.bottom()]
            .into_iter()
            .all(|edge| f32::from(edge).is_finite())
}

pub(crate) fn resolve_window_placement<Id: Copy>(
    initial: InitialWindowState,
    displays: &[(Id, Bounds<Pixels>)],
    primary: Option<(Id, Bounds<Pixels>)>,
) -> (WindowBounds, Option<Id>) {
    let desired = size(px(initial.size.0), px(initial.size.1));
    let mut screens = primary
        .into_iter()
        .chain(displays.iter().copied())
        .filter(usable_display);
    let restored = initial.origin.and_then(|origin| {
        let center = point(px(origin.0), px(origin.1)) + desired.center();
        let mut overlap = None;
        for (id, display) in screens.clone() {
            let screen = bounds_to_window_rect(display);
            let rect = clamp_rect_on_display(origin, initial.size, screen, 0.);
            // A wide saved frame may reach the screen while the resized one falls
            // entirely to its left. Check horizontal reach using the final width.
            if display.contains(&center) {
                if rect_overlaps_display(rect, screen, screen.y) {
                    return Some((id, rect));
                }
            } else if rect_overlaps_display(
                FitWindowRect {
                    y: origin.1,
                    ..rect
                },
                screen,
                screen.y,
            ) {
                overlap.get_or_insert((id, rect));
            }
        }
        overlap
    });
    let (bounds, display_id) = if let Some((id, rect)) = restored {
        let bounds = Bounds::new(point(px(rect.x), px(rect.y)), size(px(rect.w), px(rect.h)));
        (bounds, Some(id))
    } else {
        let fallback = screens.next();
        (
            centered_on_display(desired, fallback.map(|(_, d)| d)),
            fallback.map(|(id, _)| id),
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
    let anchor = anchor.filter(|_| anchor_is_normal);
    let minimum = size(px(MIN_WINDOW_SIZE.0), px(MIN_WINDOW_SIZE.1));
    let clamp =
        clamp_size_in_display_margins(anchor.map_or(default_size, |a| a.size), minimum, display);
    let origin = anchor.map_or_else(|| display.center() - clamp.size.center(), |a| a.origin);
    let step = point(px(CASCADE_STEP_PX), px(CASCADE_STEP_PX));
    let next = origin + step;
    if next.x > clamp.max.x || next.y > clamp.max.y {
        clamp.place(clamp.min + step)
    } else {
        clamp.place(next)
    }
}

/// Computes bounded placement for a custom workbench auxiliary window, clamping its
/// requested size and origin strictly within visible display bounds.
pub(crate) fn clamp_auxiliary_window_bounds(
    desired: Size<Pixels>,
    parent_bounds: Option<Bounds<Pixels>>,
    display: Option<Bounds<Pixels>>,
) -> Bounds<Pixels> {
    let Some(display) = display else {
        return Bounds::new(point(px(40.), px(40.)), desired.max(&WORKBENCH_MIN_SIZE));
    };
    let clamp = clamp_size_in_display_margins(desired, WORKBENCH_MIN_SIZE, display);
    let origin = if let Some(parent) = parent_bounds {
        let right = parent.right() + px(DISPLAY_MARGIN_X);
        let left = parent.left() - clamp.size.width - px(DISPLAY_MARGIN_X);
        if right <= clamp.max.x {
            point(right, parent.top())
        } else if left >= clamp.min.x {
            point(left, parent.top())
        } else {
            parent.origin + point(px(CASCADE_STEP_PX), px(CASCADE_STEP_PX))
        }
    } else {
        display.center() - clamp.size.center()
    };
    clamp.place(origin)
}

/// Live windows arrive in focus order. Prefer playing to paused media, then
/// the focused window, then the current owner, then the first remaining peer.
pub(crate) fn select_macos_now_playing_owner<T>(
    current_owner: Option<u64>,
    candidates: impl Iterator<Item = (u64, bool, Option<T>)>,
) -> Option<(u64, T)> {
    candidates
        .enumerate()
        .filter_map(|(i, (id, playing, media))| {
            let rank = (!playing, i != 0, current_owner != Some(id));
            Some((rank, id, media?))
        })
        .min_by_key(|(rank, ..)| *rank)
        .map(|(_, id, media)| (id, media))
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
    use gpui::{Bounds, WindowBounds, point, px, size};
    use iris_app::{InitialWindowMode, InitialWindowState};

    use super::{
        CASCADE_STEP_PX, cascade_window_bounds, clamp_auxiliary_window_bounds,
        resolve_playback_claim_winner, resolve_window_placement, select_macos_now_playing_owner,
    };

    #[test]
    fn restored_titlebar_must_still_overlap_after_the_frame_shrinks() {
        let screen = (
            1,
            Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(720.))),
        );
        let saved = InitialWindowState {
            origin: Some((-1920., 80.)),
            size: (3840., 1080.),
            mode: InitialWindowMode::Maximized,
        };
        let (placed, id) = resolve_window_placement(saved, &[screen], Some(screen));
        assert_eq!(id, Some(1));
        assert_eq!(
            placed,
            WindowBounds::Maximized(Bounds::new(
                point(px(12.), px(24.)),
                size(px(1256.), px(672.))
            ))
        );
    }

    #[test]
    fn transient_invalid_primary_cannot_hide_a_valid_display() {
        let mut invalid = Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(720.)));
        let second = (2, invalid);
        invalid.origin.y = px(f32::NAN);
        let initial = InitialWindowState {
            origin: Some((100., 50.)),
            size: (980., 650.),
            mode: InitialWindowMode::Windowed,
        };
        assert_eq!(
            resolve_window_placement(initial, &[second], Some((1, invalid))),
            resolve_window_placement(initial, &[second], None),
        );
    }

    #[test]
    fn margins_yield_to_the_minimum_window_size() {
        let origin = point(px(-720.), px(-400.));
        let display = Bounds::new(origin, size(px(480.), px(300.)));
        assert_eq!(
            cascade_window_bounds(Some(display), true, display.size, display),
            display
        );
        let panel = Bounds::new(origin, size(px(240.), px(120.)));
        assert_eq!(
            clamp_auxiliary_window_bounds(display.size, None, Some(panel)),
            panel
        );
    }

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
        let choose = |owner, windows: &[(u64, bool, bool)]| {
            select_macos_now_playing_owner(
                owner,
                windows
                    .iter()
                    .map(|&(id, has_media, playing)| (id, playing, has_media.then_some(id))),
            )
            .map(|(id, media)| {
                assert_eq!(id, media);
                id
            })
        };
        // Window 1 playing, Window 2 focused but idle -> Window 1 keeps ownership.
        assert_eq!(
            choose(Some(1), &[(2, false, false), (1, true, true)]),
            Some(1)
        );
        // Window 2 focused and actively playing -> Window 2 takes ownership from Window 1.
        assert_eq!(
            choose(Some(1), &[(2, true, true), (1, true, true)]),
            Some(2)
        );
        // Window 2 closes (no longer in candidates) -> hands off cleanly to Window 1.
        assert_eq!(choose(Some(2), &[(1, true, true)]), Some(1));
        // Both paused -> focused MRU window with media wins.
        assert_eq!(
            choose(Some(1), &[(2, true, false), (1, true, false)]),
            Some(2)
        );
        // No windows with media -> clears Now Playing.
        assert_eq!(choose(Some(1), &[(2, false, false)]), None);
        // Yielding focused Window 1 while background Window 2 claims playback hands off immediately.
        assert_eq!(
            choose(Some(1), &[(1, true, false), (2, true, true)]),
            Some(2)
        );
        // Focused photo window + transiently paused windows preserve newly claimed owner (Window 2).
        assert_eq!(
            choose(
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
