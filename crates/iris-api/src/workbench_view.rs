//! Declarative custom workbench view contracts, canonical validator, pure geometry/grid math,
//! and non-interactive Wasm decorative region nodes (Issue #269 / Plugin API 0.0.3).
//!
//! Normal dependency remains `serde`-only. No `#[serde(skip_serializing_if = ...)]` is used
//! anywhere so `iris-base::bounded_json::decode_exact` preserves round-trip key parity.

mod geometry;
mod schema;
#[cfg(test)]
mod tests;
mod validate;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::font::{MAX_THEME_FONTS, is_safe_font_asset_path, is_valid_font_slot};
use crate::manifest::is_safe_asset_path;
use crate::{Color, LayoutDirection, PresetWindowFrame, is_valid_hex_color, is_valid_id};

pub use geometry::{ArcDragSample, ArcEdge, ArcSpec, GridMetrics};
pub use schema::{
    ButtonShape, CatalogSource, ComponentFormat, ComponentPresentation, DecorClock, DecorNode,
    FlowAlign, FlowDirection, ImageBindSpec, RangeShape, TextFormat, TextSpec, ViewAction,
    ViewBinding, ViewNode, WorkbenchViewDoc, validate_decor_nodes,
};
pub use validate::{
    ComponentContract, ComponentField, ComponentOperation, DerivedWorkbenchScope,
    WorkbenchDiagnostic, WorkbenchRole, WorkbenchValidationContext, validate_workbench_view,
};

pub const WORKBENCH_MIN_WIDTH: u32 = 240;
pub const WORKBENCH_MAX_WIDTH: u32 = 3840;
pub const WORKBENCH_MIN_HEIGHT: u32 = 120;
pub const WORKBENCH_MAX_HEIGHT: u32 = 2160;
pub const WORKBENCH_MAX_AUXILIARY_WINDOWS: usize = 8;
pub const WORKBENCH_MAX_ICONS: usize = 128;
pub const WORKBENCH_MAX_NODES: usize = 512;
pub const WORKBENCH_MAX_DEPTH: usize = 16;
pub const WORKBENCH_MAX_PREFETCH_ROWS: u8 = 4;
pub const WORKBENCH_MIN_GRID_COLUMN_WIDTH: f32 = 48.0;
pub const WORKBENCH_MAX_DECOR_NODES: usize = 256;
pub const WORKBENCH_MAX_POLYLINE_POINTS: usize = 256;

pub(super) const MAX_CANVAS_EXTENT: f32 = 4096.0;
pub(super) const MAX_STROKE_WIDTH: f32 = 256.0;
pub(super) const MAX_TEXT_VALUE_BYTES: usize = 256;

pub fn is_valid_workbench_window_size(size: [u32; 2]) -> bool {
    (WORKBENCH_MIN_WIDTH..=WORKBENCH_MAX_WIDTH).contains(&size[0])
        && (WORKBENCH_MIN_HEIGHT..=WORKBENCH_MAX_HEIGHT).contains(&size[1])
}

/// Optional window frame and initial logical dimensions for a custom workbench.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkbenchWindowSpec {
    pub frame: Option<PresetWindowFrame>,
    pub initial_size: Option<[u32; 2]>,
}

/// Auxiliary tool/inspector window declared by a custom workbench.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuxiliaryWindowSpec {
    pub id: String,
    pub view: String,
    #[serde(default)]
    pub initial_size: Option<[u32; 2]>,
}

/// Manifest declaration of a plugin's custom declarative workbench (`Manifest.workbench`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkbenchSpec {
    pub view: String,
    #[serde(default)]
    pub window: Option<WorkbenchWindowSpec>,
    #[serde(default)]
    pub icons: BTreeMap<String, String>,
    /// Optional read-only bundled font assets (`assets/*.ttf` / `assets/*.otf`) keyed by
    /// slot (`"ui"` or `"mono"`), isolated per package/window (API `>= 0.1.5`).
    #[serde(default)]
    pub fonts: BTreeMap<String, String>,
    /// Optional default structural layout direction (`"ltr"` | `"rtl"`, API `>= 0.1.5`).
    #[serde(default)]
    pub direction: Option<LayoutDirection>,
    #[serde(default)]
    pub auxiliary: Vec<AuxiliaryWindowSpec>,
}

impl WorkbenchSpec {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !is_safe_asset_path(&self.view, ".json") {
            return Err("invalid workbench view path");
        }
        if let Some(win) = &self.window
            && let Some(size) = win.initial_size
            && !is_valid_workbench_window_size(size)
        {
            return Err("invalid workbench window initial_size");
        }
        if self.icons.len() > WORKBENCH_MAX_ICONS {
            return Err("too many workbench icons");
        }
        for (icon_id, asset_path) in &self.icons {
            if !is_valid_id(icon_id) || !is_safe_asset_path(asset_path, ".svg") {
                return Err("invalid workbench icon declaration");
            }
        }
        if self.fonts.len() > MAX_THEME_FONTS {
            return Err("too many workbench fonts");
        }
        for (slot, asset_path) in &self.fonts {
            if !is_valid_font_slot(slot) || !is_safe_font_asset_path(asset_path) {
                return Err("invalid workbench font declaration");
            }
        }
        if self.auxiliary.len() > WORKBENCH_MAX_AUXILIARY_WINDOWS {
            return Err("too many workbench auxiliary windows");
        }
        let mut aux_ids = BTreeSet::new();
        for aux in &self.auxiliary {
            if !is_valid_id(&aux.id)
                || !aux_ids.insert(aux.id.as_str())
                || !is_safe_asset_path(&aux.view, ".json")
            {
                return Err("invalid workbench auxiliary window");
            }
            if let Some(size) = aux.initial_size
                && !is_valid_workbench_window_size(size)
            {
                return Err("invalid workbench auxiliary window initial_size");
            }
        }
        Ok(())
    }

    pub fn auxiliary_id_set(&self) -> BTreeSet<String> {
        self.auxiliary.iter().map(|a| a.id.clone()).collect()
    }
}

pub(super) fn valid_point(p: [f32; 2]) -> bool {
    p[0].is_finite() && p[1].is_finite()
}

pub(super) fn valid_pos_finite(v: f32, max: f32) -> bool {
    v.is_finite() && v > 0.0 && v <= max
}

pub(super) fn valid_non_neg_finite(v: f32, max: f32) -> bool {
    v.is_finite() && v >= 0.0 && v <= max
}

pub(super) fn valid_unit_finite(v: f32) -> bool {
    v.is_finite() && (0.0..=1.0).contains(&v)
}

pub(super) fn valid_color(color: &Color) -> bool {
    match color {
        Color::Hex(hex) => is_valid_hex_color(hex),
        _ => true,
    }
}
