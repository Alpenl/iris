//! Explicit structural RTL / bidirectional layout mirroring helpers for custom
//! declarative workbenches.
//!
//! Security red line: layout direction is ALWAYS structural (`LayoutDirection::Ltr | Rtl`
//! on theme, workbench, container, or resolved BCP-47 locale tag). Untrusted strings
//! containing Unicode bidi override / isolate control characters continue to be strictly
//! rejected by `iris_api::manifest::is_bidi_control` and `iris_base::text::is_bidi_format`.

use iris_api::{ArcSpec, FlowAlign, LayoutDirection};
use iris_core::locale::UiLocale;

/// Physical horizontal main-axis justification derived from logical [`FlowAlign`]
/// and active [`LayoutDirection`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PhysicalJustify {
    Left,
    Center,
    Right,
}

/// Physical cross-axis alignment inside a vertical `Column` flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PhysicalCrossAlign {
    Left,
    Center,
    Right,
}

/// Resolves the effective root [`LayoutDirection`] for a custom workbench window:
/// 1. Explicit `devtools` mock scenario direction override (always `None` in release builds)
/// 2. `workbench.direction`
/// 3. Active plugin `theme.direction`
/// 4. Locale-derived default (`LayoutDirection::from_locale_tag(active_locale)`)
pub(super) fn resolve_workbench_direction(
    devtools_override: Option<LayoutDirection>,
    workbench_dir: Option<LayoutDirection>,
    theme_dir: Option<LayoutDirection>,
    active_locale: &str,
) -> LayoutDirection {
    devtools_override
        .or(workbench_dir)
        .or(theme_dir)
        .unwrap_or_else(|| LayoutDirection::from_locale_tag(active_locale))
}

/// Resolves a container's effective direction from its inherited parent direction and
/// optional explicit `layout_direction` override.
#[inline]
pub(super) const fn resolve_container_direction(
    inherited: LayoutDirection,
    override_dir: Option<LayoutDirection>,
) -> LayoutDirection {
    match override_dir {
        Some(dir) => dir,
        None => inherited,
    }
}

/// Resolves physical `(left, right)` padding from uniform `base_padding` and logical
/// `padding_start` / `padding_end` according to `dir`.
pub(super) fn resolve_horizontal_padding(
    dir: LayoutDirection,
    base_padding: f32,
    padding_start: Option<f32>,
    padding_end: Option<f32>,
) -> (f32, f32) {
    let base = if base_padding.is_finite() {
        base_padding.max(0.0)
    } else {
        0.0
    };
    let start = padding_start
        .filter(|v| v.is_finite())
        .map_or(base, |v| v.max(0.0));
    let end = padding_end
        .filter(|v| v.is_finite())
        .map_or(base, |v| v.max(0.0));
    match dir {
        LayoutDirection::Ltr => (start, end),
        LayoutDirection::Rtl => (end, start),
    }
}

/// Reverses horizontal child order in RTL so logical start-to-end flows right-to-left.
#[inline]
pub(super) fn mirror_horizontal_items<T>(dir: LayoutDirection, mut items: Vec<T>) -> Vec<T> {
    if dir.is_rtl() {
        items.reverse();
    }
    items
}

/// Maps logical [`FlowAlign`] on a horizontal `Row` to physical horizontal justification.
pub(super) const fn resolve_row_justify(
    dir: LayoutDirection,
    align: Option<FlowAlign>,
) -> Option<PhysicalJustify> {
    let Some(align) = align else {
        return match dir {
            LayoutDirection::Ltr => None,
            // Default horizontal row start in RTL anchors to the right edge.
            LayoutDirection::Rtl => Some(PhysicalJustify::Right),
        };
    };
    Some(match (dir, align) {
        (LayoutDirection::Ltr, FlowAlign::Start) | (LayoutDirection::Rtl, FlowAlign::End) => {
            PhysicalJustify::Left
        }
        (LayoutDirection::Ltr, FlowAlign::End) | (LayoutDirection::Rtl, FlowAlign::Start) => {
            PhysicalJustify::Right
        }
        (_, FlowAlign::Center) => PhysicalJustify::Center,
    })
}

/// Maps logical [`FlowAlign`] on a vertical `Column` to physical horizontal cross-axis alignment.
pub(super) const fn resolve_column_cross_align(
    dir: LayoutDirection,
    align: Option<FlowAlign>,
) -> Option<PhysicalCrossAlign> {
    match (dir, align) {
        (LayoutDirection::Ltr, Some(FlowAlign::Start))
        | (LayoutDirection::Rtl, Some(FlowAlign::End)) => Some(PhysicalCrossAlign::Left),
        (LayoutDirection::Ltr, Some(FlowAlign::End))
        | (LayoutDirection::Rtl, Some(FlowAlign::Start)) => Some(PhysicalCrossAlign::Right),
        (_, Some(FlowAlign::Center)) => Some(PhysicalCrossAlign::Center),
        _ => None,
    }
}

/// Computes the physical `(x_start, x_end)` fill span for a horizontal `RangeShape::Bar`
/// in logical canvas coordinates (`Ltr`: left->right, `Rtl`: right->left).
pub(super) fn bar_fill_segment(
    origin_x: f32,
    width: f32,
    ratio: f64,
    dir: LayoutDirection,
) -> (f32, f32) {
    let r = if ratio.is_finite() {
        ratio.clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let w = width.max(0.0);
    match dir {
        LayoutDirection::Ltr => (origin_x, origin_x + w * r),
        LayoutDirection::Rtl => (origin_x + w * (1.0 - r), origin_x + w),
    }
}

/// Converts a pointer X coordinate inside a `RangeShape::Bar` bounds into a normalized
/// `0.0..=1.0` progress ratio respecting `dir` (`Rtl` maps right edge -> `0.0`, left edge -> `1.0`).
pub(super) fn bar_ratio_from_pointer(
    pointer_x: f32,
    bounds_origin_x: f32,
    bounds_width: f32,
    dir: LayoutDirection,
) -> f64 {
    if !pointer_x.is_finite()
        || !bounds_origin_x.is_finite()
        || !bounds_width.is_finite()
        || bounds_width <= 0.0
    {
        return 0.0;
    }
    let ltr = (f64::from(pointer_x - bounds_origin_x) / f64::from(bounds_width)).clamp(0.0, 1.0);
    match dir {
        LayoutDirection::Ltr => ltr,
        LayoutDirection::Rtl => (1.0 - ltr).clamp(0.0, 1.0),
    }
}

/// Mirrors an [`ArcSpec`] horizontally across `canvas_width` in RTL so radial dial
/// painting, hit-testing, and drag sampling advance right-to-left seamlessly.
pub(super) fn mirror_arc_spec(arc: ArcSpec, canvas_width: f32, dir: LayoutDirection) -> ArcSpec {
    if !dir.is_rtl() || !canvas_width.is_finite() || canvas_width <= 0.0 {
        return arc;
    }
    let mirrored_start = (180.0 - arc.start_deg).rem_euclid(360.0);
    ArcSpec {
        center: [canvas_width - arc.center[0], arc.center[1]],
        radius: arc.radius,
        start_deg: mirrored_start,
        sweep_deg: -arc.sweep_deg,
        width: arc.width,
    }
}

/// Resolves keyboard slider arrow-key deltas respecting `dir`:
/// - `up` / `down` are direction-invariant (`+step` / `-step`)
/// - `Ltr`: `right` = `+step`, `left` = `-step`
/// - `Rtl`: `left` = `+step`, `right` = `-step`
pub(super) fn range_arrow_step(key: &str, step: f64, dir: LayoutDirection) -> Option<f64> {
    match key {
        "up" => Some(step),
        "down" => Some(-step),
        "right" => Some(if dir.is_rtl() { -step } else { step }),
        "left" => Some(if dir.is_rtl() { step } else { -step }),
        _ => None,
    }
}

/// Returns direction-aware navigation chrome labels `(back, forward)` for host `Pages` bars.
pub(super) const fn nav_cue_labels(
    loc: UiLocale,
    dir: LayoutDirection,
) -> (&'static str, &'static str) {
    match (loc, dir) {
        (UiLocale::ZhHans, LayoutDirection::Ltr) => ("← 后退", "前进 →"),
        (UiLocale::ZhHans, LayoutDirection::Rtl) => ("后退 →", "← 前进"),
        (UiLocale::En, LayoutDirection::Ltr) => ("← Back", "Forward →"),
        (UiLocale::En, LayoutDirection::Rtl) => ("Back →", "← Forward"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direction_resolution_respects_precedence_and_locale_fallback() {
        // Explicit devtools override beats everything.
        assert_eq!(
            resolve_workbench_direction(
                Some(LayoutDirection::Rtl),
                Some(LayoutDirection::Ltr),
                Some(LayoutDirection::Ltr),
                "en",
            ),
            LayoutDirection::Rtl
        );
        // Workbench direction beats theme direction and locale.
        assert_eq!(
            resolve_workbench_direction(
                None,
                Some(LayoutDirection::Rtl),
                Some(LayoutDirection::Ltr),
                "en",
            ),
            LayoutDirection::Rtl
        );
        // Theme direction beats locale.
        assert_eq!(
            resolve_workbench_direction(None, None, Some(LayoutDirection::Rtl), "zh-Hans"),
            LayoutDirection::Rtl
        );
        // Locale fallback detects Arabic / Hebrew / Persian / Urdu automatically.
        for rtl_tag in ["ar", "ar-SA", "he", "he-IL", "fa-IR", "ur-PK"] {
            assert_eq!(
                resolve_workbench_direction(None, None, None, rtl_tag),
                LayoutDirection::Rtl,
                "{rtl_tag}"
            );
        }
        assert_eq!(
            resolve_workbench_direction(None, None, None, "en-US"),
            LayoutDirection::Ltr
        );
    }

    #[test]
    fn horizontal_padding_alignment_and_row_order_mirror_in_rtl() {
        assert_eq!(
            resolve_horizontal_padding(LayoutDirection::Ltr, 8.0, Some(20.0), Some(4.0)),
            (20.0, 4.0)
        );
        assert_eq!(
            resolve_horizontal_padding(LayoutDirection::Rtl, 8.0, Some(20.0), Some(4.0)),
            (4.0, 20.0)
        );
        // Unspecified end falls back to base padding cleanly.
        assert_eq!(
            resolve_horizontal_padding(LayoutDirection::Rtl, 10.0, Some(24.0), None),
            (10.0, 24.0)
        );

        assert_eq!(
            mirror_horizontal_items(LayoutDirection::Ltr, vec!["first", "mid", "last"]),
            vec!["first", "mid", "last"]
        );
        assert_eq!(
            mirror_horizontal_items(LayoutDirection::Rtl, vec!["first", "mid", "last"]),
            vec!["last", "mid", "first"]
        );

        assert_eq!(
            resolve_row_justify(LayoutDirection::Ltr, Some(FlowAlign::Start)),
            Some(PhysicalJustify::Left)
        );
        assert_eq!(
            resolve_row_justify(LayoutDirection::Rtl, Some(FlowAlign::Start)),
            Some(PhysicalJustify::Right)
        );
        assert_eq!(
            resolve_row_justify(LayoutDirection::Rtl, Some(FlowAlign::End)),
            Some(PhysicalJustify::Left)
        );
        assert_eq!(
            resolve_column_cross_align(LayoutDirection::Rtl, Some(FlowAlign::Start)),
            Some(PhysicalCrossAlign::Right)
        );
        assert_eq!(
            resolve_column_cross_align(LayoutDirection::Rtl, Some(FlowAlign::End)),
            Some(PhysicalCrossAlign::Left)
        );
    }

    #[test]
    fn bar_and_arc_progress_and_arrow_keys_mirror_consistently_in_rtl() {
        // Bar fill segment
        assert_eq!(
            bar_fill_segment(10.0, 200.0, 0.25, LayoutDirection::Ltr),
            (10.0, 60.0)
        );
        assert_eq!(
            bar_fill_segment(10.0, 200.0, 0.25, LayoutDirection::Rtl),
            (160.0, 210.0)
        );

        // Bar pointer mapping: clicking right edge is 0% in RTL, 100% in LTR.
        assert!(
            (bar_ratio_from_pointer(210.0, 10.0, 200.0, LayoutDirection::Ltr) - 1.0).abs() < 1e-6
        );
        assert!(
            (bar_ratio_from_pointer(210.0, 10.0, 200.0, LayoutDirection::Rtl) - 0.0).abs() < 1e-6
        );
        assert!(
            (bar_ratio_from_pointer(60.0, 10.0, 200.0, LayoutDirection::Rtl) - 0.75).abs() < 1e-6
        );

        // Arc horizontal mirror across 240px canvas
        let ltr_arc = ArcSpec {
            center: [120.0, 120.0],
            radius: 90.0,
            start_deg: 135.0,
            sweep_deg: 270.0,
            width: 10.0,
        };
        let rtl_arc = mirror_arc_spec(ltr_arc, 240.0, LayoutDirection::Rtl);
        assert_eq!(rtl_arc.center, [120.0, 120.0]);
        assert_eq!(rtl_arc.start_deg, 45.0);
        assert_eq!(rtl_arc.sweep_deg, -270.0);
        assert!(rtl_arc.is_valid());
        // Sampling pointer at 25% of RTL arc (top-right, ~337.5 deg) maps cleanly to ~0.25.
        let deg_q = rtl_arc.ratio_to_deg(0.25).to_radians();
        let pt_q = [
            rtl_arc.center[0] + rtl_arc.radius * deg_q.cos(),
            rtl_arc.center[1] + rtl_arc.radius * deg_q.sin(),
        ];
        assert!(rtl_arc.hit_test(pt_q, 24.0));
        let drag = rtl_arc.sample_drag(pt_q, 0.0, None);
        assert!((drag.ratio - 0.25).abs() < 1e-3);

        // Arrow key inversion in RTL (horizontal only; vertical unchanged)
        assert_eq!(
            range_arrow_step("right", 5.0, LayoutDirection::Ltr),
            Some(5.0)
        );
        assert_eq!(
            range_arrow_step("left", 5.0, LayoutDirection::Ltr),
            Some(-5.0)
        );
        assert_eq!(
            range_arrow_step("left", 5.0, LayoutDirection::Rtl),
            Some(5.0)
        );
        assert_eq!(
            range_arrow_step("right", 5.0, LayoutDirection::Rtl),
            Some(-5.0)
        );
        assert_eq!(range_arrow_step("up", 5.0, LayoutDirection::Rtl), Some(5.0));
        assert_eq!(
            range_arrow_step("down", 5.0, LayoutDirection::Rtl),
            Some(-5.0)
        );
    }

    #[test]
    fn nav_cues_mirror_and_bidi_control_anti_spoofing_red_line_holds_in_rtl() {
        let (ltr_back, ltr_fwd) = nav_cue_labels(UiLocale::En, LayoutDirection::Ltr);
        let (rtl_back, rtl_fwd) = nav_cue_labels(UiLocale::En, LayoutDirection::Rtl);
        assert!(ltr_back.starts_with('←') && ltr_fwd.ends_with('→'));
        assert!(rtl_back.ends_with('→') && rtl_fwd.starts_with('←'));

        // Long translated Arabic / Hebrew text without bidi override controls is valid!
        let long_rtl = "تشغيل الفيديو بدقة عالية مع دعم كامل للتخطيط من اليمين إلى اليسار \
                        والعناوين المترجمة الطويلة في واجهة العمل المخصصة للمستخدمين";
        assert!(iris_api::validate_single_line(long_rtl, 512).is_ok());
        assert!(!long_rtl.chars().any(iris_api::manifest::is_bidi_control));

        // Anti-spoofing red line: untrusted strings with RLO / LRI / RLI / FSI / PDF / LRM
        // remain strictly rejected even when structural RTL mode is active!
        for spoof in [
            "مرحبا \u{202E}txt.exe",
            "שלום \u{2066}hidden\u{2069}",
            "العنوان \u{200F}spoof",
        ] {
            assert!(
                iris_api::validate_single_line(spoof, 256).is_err(),
                "must reject bidi control char in {spoof:?}"
            );
        }
    }
}
