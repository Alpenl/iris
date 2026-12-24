//! Pure arc geometry and responsive virtualized grid math for declarative workbenches.

use serde::{Deserialize, Serialize};

use super::{WORKBENCH_MAX_PREFETCH_ROWS, WORKBENCH_MIN_GRID_COLUMN_WIDTH, valid_point};

/// Endpoint of an open arc range where dragging crossed into the inactive gap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArcEdge {
    Start,
    End,
}

/// Pure drag-sampling output for [`ArcSpec::sample_drag`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArcDragSample {
    pub ratio: f64,
    pub locked_edge: Option<ArcEdge>,
    pub in_dead_zone: bool,
}

/// Pure circular arc geometry for Issue #269 06§5 hit-testing and drag sampling.
///
/// Coordinate convention: screen space (`+x` right = `0°`, `+y` down = `90°`, clockwise positive).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArcSpec {
    pub center: [f32; 2],
    pub radius: f32,
    pub start_deg: f32,
    pub sweep_deg: f32,
    pub width: f32,
}

impl ArcSpec {
    pub fn is_valid(&self) -> bool {
        valid_point(self.center)
            && self.radius.is_finite()
            && self.radius > 0.0
            && self.start_deg.is_finite()
            && self.sweep_deg.is_finite()
            && self.sweep_deg != 0.0
            && self.sweep_deg.abs() <= 360.0
            && self.width.is_finite()
            && self.width > 0.0
    }

    /// Center dead-zone radius inside which pointer angle jitter preserves `prev_ratio`.
    pub fn dead_zone_radius(&self) -> f32 {
        if !self.is_valid() {
            return 0.0;
        }
        let max_safe = (self.radius - self.width * 0.5).max(0.0);
        (self.radius * 0.2).min(16.0).min(max_safe)
    }

    /// Maps normalized progress `ratio` (`0.0..=1.0`) to an angle in degrees.
    pub fn ratio_to_deg(&self, ratio: f64) -> f32 {
        let clamped = if ratio.is_finite() {
            ratio.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.start_deg + self.sweep_deg * (clamped as f32)
    }

    fn sweep_delta_deg(&self, dx: f64, dy: f64) -> f64 {
        let theta = dy.atan2(dx).to_degrees().rem_euclid(360.0);
        if self.sweep_deg > 0.0 {
            (theta - f64::from(self.start_deg)).rem_euclid(360.0)
        } else {
            (f64::from(self.start_deg) - theta).rem_euclid(360.0)
        }
    }

    /// Returns `true` when `point` lies within the radial stroke band (`hit_width`) AND inside
    /// the active angular sweep (rejecting the inactive gap and center).
    pub fn hit_test(&self, point: [f32; 2], hit_width: f32) -> bool {
        if !self.is_valid() || !valid_point(point) || !hit_width.is_finite() || hit_width <= 0.0 {
            return false;
        }
        let dx = f64::from(point[0] - self.center[0]);
        let dy = f64::from(point[1] - self.center[1]);
        let dist = dx.hypot(dy);
        if dist <= 1e-6 {
            return false;
        }
        let half_band = f64::from(hit_width.max(self.width)) * 0.5;
        if (dist - f64::from(self.radius)).abs() > half_band {
            return false;
        }
        let abs_sweep = f64::from(self.sweep_deg.abs());
        if abs_sweep >= 360.0 {
            return true;
        }
        let delta = self.sweep_delta_deg(dx, dy);
        const EPS_DEG: f64 = 1e-4;
        delta <= abs_sweep + EPS_DEG || (360.0 - delta) <= EPS_DEG
    }

    /// Samples an active pointer drag along this arc:
    /// - Points inside the center dead-zone preserve `prev_ratio` and `locked_edge`.
    /// - Entering the inactive gap locks to the crossed endpoint (`Start` -> `0.0`, `End` -> `1.0`)
    ///   until the pointer returns past that endpoint onto the corresponding side of the arc.
    pub fn sample_drag(
        &self,
        point: [f32; 2],
        prev_ratio: f64,
        locked_edge: Option<ArcEdge>,
    ) -> ArcDragSample {
        let prev = if prev_ratio.is_finite() {
            prev_ratio.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if !self.is_valid() || !valid_point(point) {
            return ArcDragSample {
                ratio: prev,
                locked_edge,
                in_dead_zone: true,
            };
        }
        let dx = f64::from(point[0] - self.center[0]);
        let dy = f64::from(point[1] - self.center[1]);
        let dist = dx.hypot(dy);
        if dist < f64::from(self.dead_zone_radius()) || dist <= 1e-6 {
            return ArcDragSample {
                ratio: prev,
                locked_edge,
                in_dead_zone: true,
            };
        }

        let abs_sweep = f64::from(self.sweep_deg.abs()).min(360.0);
        let delta = self.sweep_delta_deg(dx, dy);

        if abs_sweep >= 360.0 {
            return ArcDragSample {
                ratio: (delta / 360.0).clamp(0.0, 1.0),
                locked_edge: None,
                in_dead_zone: false,
            };
        }

        const EPS_DEG: f64 = 1e-4;
        let in_arc = delta <= abs_sweep + EPS_DEG || (360.0 - delta) <= EPS_DEG;
        let raw_ratio = if (360.0 - delta) <= EPS_DEG {
            0.0
        } else {
            (delta / abs_sweep).clamp(0.0, 1.0)
        };

        match locked_edge {
            Some(ArcEdge::End) => {
                if in_arc && raw_ratio >= 0.5 {
                    ArcDragSample {
                        ratio: raw_ratio,
                        locked_edge: None,
                        in_dead_zone: false,
                    }
                } else {
                    ArcDragSample {
                        ratio: 1.0,
                        locked_edge: Some(ArcEdge::End),
                        in_dead_zone: false,
                    }
                }
            }
            Some(ArcEdge::Start) => {
                if in_arc && raw_ratio <= 0.5 {
                    ArcDragSample {
                        ratio: raw_ratio,
                        locked_edge: None,
                        in_dead_zone: false,
                    }
                } else {
                    ArcDragSample {
                        ratio: 0.0,
                        locked_edge: Some(ArcEdge::Start),
                        in_dead_zone: false,
                    }
                }
            }
            None => {
                if in_arc {
                    ArcDragSample {
                        ratio: raw_ratio,
                        locked_edge: None,
                        in_dead_zone: false,
                    }
                } else {
                    // Determine which endpoint was crossed via shortest angular path from prev.
                    let prev_angle = prev * abs_sweep;
                    let cw_dist = (delta - prev_angle).rem_euclid(360.0);
                    let ccw_dist = (prev_angle - delta).rem_euclid(360.0);
                    if cw_dist <= ccw_dist {
                        ArcDragSample {
                            ratio: 1.0,
                            locked_edge: Some(ArcEdge::End),
                            in_dead_zone: false,
                        }
                    } else {
                        ArcDragSample {
                            ratio: 0.0,
                            locked_edge: Some(ArcEdge::Start),
                            in_dead_zone: false,
                        }
                    }
                }
            }
        }
    }
}

/// Responsive virtualized grid metrics (Issue #269 06§13).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridMetrics {
    pub columns: u32,
    pub column_width: f32,
    pub visible_rows: u32,
    pub prefetch_rows: u8,
    pub materialized_rows: u32,
    pub materialized_slots: u32,
}

impl GridMetrics {
    /// Computes column count, column width, and overscan materialization slots
    /// (`visible_rows + prefetch_rows above + prefetch_rows below`).
    pub fn compute(
        content_width: f32,
        min_column_width: f32,
        gap: f32,
        visible_rows: u32,
        prefetch_rows: u8,
    ) -> Self {
        let min_col = if min_column_width.is_finite() {
            min_column_width.max(WORKBENCH_MIN_GRID_COLUMN_WIDTH)
        } else {
            WORKBENCH_MIN_GRID_COLUMN_WIDTH
        };
        let safe_gap = if gap.is_finite() && gap >= 0.0 {
            gap
        } else {
            0.0
        };
        let safe_width = if content_width.is_finite() && content_width > 0.0 {
            content_width
        } else {
            0.0
        };
        let stride = min_col + safe_gap;
        let columns = if stride > 0.0 {
            (((safe_width + safe_gap) / stride).floor() as u32).max(1)
        } else {
            1
        };
        let total_gaps = safe_gap * (columns.saturating_sub(1) as f32);
        let column_width = if safe_width > total_gaps {
            (safe_width - total_gaps) / (columns as f32)
        } else {
            safe_width.max(min_col)
        };
        let clamped_prefetch = prefetch_rows.min(WORKBENCH_MAX_PREFETCH_ROWS);
        let materialized_rows = if visible_rows == 0 {
            0
        } else {
            visible_rows.saturating_add(u32::from(clamped_prefetch) * 2)
        };
        let materialized_slots = columns.saturating_mul(materialized_rows);
        Self {
            columns,
            column_width,
            visible_rows,
            prefetch_rows: clamped_prefetch,
            materialized_rows,
            materialized_slots,
        }
    }

    /// Returns the `[start, end)` item slice materialized for `first_visible_row`.
    pub fn visible_item_range(&self, first_visible_row: u32, item_count: usize) -> (usize, usize) {
        if item_count == 0 || self.visible_rows == 0 || self.columns == 0 {
            return (0, 0);
        }
        let cols = self.columns as usize;
        let start_row = first_visible_row.saturating_sub(u32::from(self.prefetch_rows)) as usize;
        let end_row = (first_visible_row as usize)
            .saturating_add(self.visible_rows as usize)
            .saturating_add(self.prefetch_rows as usize);
        let start = start_row.saturating_mul(cols).min(item_count);
        let end = end_row.saturating_mul(cols).min(item_count);
        (start, end)
    }
}
