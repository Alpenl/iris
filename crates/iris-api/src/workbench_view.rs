//! Declarative custom workbench view contracts, canonical validator, pure geometry/grid math,
//! and non-interactive Wasm decorative region nodes (Issue #269 / Plugin API 0.0.3).
//!
//! Normal dependency remains `serde`-only. No `#[serde(skip_serializing_if = ...)]` is used
//! anywhere so `iris-base::bounded_json::decode_exact` preserves round-trip key parity.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::manifest::{has_disallowed_single_line_char, is_safe_asset_path};
use crate::{Color, PresetWindowFrame, is_valid_hex_color, is_valid_id};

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

const MAX_CANVAS_EXTENT: f32 = 4096.0;
const MAX_STROKE_WIDTH: f32 = 256.0;
const MAX_TEXT_VALUE_BYTES: usize = 256;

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

/// Flow container main axis direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowDirection {
    Row,
    #[default]
    Column,
}

/// Host-formatted readout style for `ViewNode::Text`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextFormat {
    Time,
    Percent,
    Speed,
    #[default]
    Plain,
}

/// Host-owned reactive data bindings available to declarative workbench views.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ViewBinding {
    #[serde(rename = "playback.position")]
    PlaybackPosition,
    #[serde(rename = "media.title")]
    MediaTitle,
    #[serde(rename = "lyrics.current_line")]
    LyricsCurrentLine,
    #[serde(rename = "media.sources")]
    MediaSources,
    #[serde(rename = "source.entries")]
    SourceEntries,
    #[serde(rename = "selection.name")]
    SelectionName,
    #[serde(rename = "item.name")]
    ItemName,
    #[serde(rename = "item.thumbnail")]
    ItemThumbnail,
}

impl ViewBinding {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PlaybackPosition => "playback.position",
            Self::MediaTitle => "media.title",
            Self::LyricsCurrentLine => "lyrics.current_line",
            Self::MediaSources => "media.sources",
            Self::SourceEntries => "source.entries",
            Self::SelectionName => "selection.name",
            Self::ItemName => "item.name",
            Self::ItemThumbnail => "item.thumbnail",
        }
    }

    pub const fn is_item_scoped(self) -> bool {
        matches!(self, Self::ItemName | Self::ItemThumbnail)
    }

    pub const fn is_collection(self) -> bool {
        matches!(self, Self::MediaSources | Self::SourceEntries)
    }

    pub const fn is_image(self) -> bool {
        matches!(self, Self::ItemThumbnail)
    }
}

/// Fixed host-owned direct user actions triggered by declarative workbench controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewAction {
    SeekAbsolute,
    TogglePlayback,
    ToggleFullscreen,
    OpenAuxiliary,
    BrowseSource,
    OpenEntry,
    PlayEntry,
    EntryActions,
    ChooseSubtitle,
    TranslateTrack,
    NavigateBack,
    NavigateTo,
}

impl ViewAction {
    pub const fn is_page_navigation(self) -> bool {
        matches!(
            self,
            Self::BrowseSource | Self::OpenEntry | Self::PlayEntry | Self::NavigateTo
        )
    }
}

/// Declarative text source for `Button.label` / `Range.label`: at least one of
/// `bind`, `value`, or `message_key` must be present.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TextSpec {
    pub bind: Option<ViewBinding>,
    pub value: Option<String>,
    pub message_key: Option<String>,
}

/// Declarative image binding for collection items (`item.thumbnail`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageBindSpec {
    pub bind: ViewBinding,
    #[serde(default)]
    pub aspect: Option<[u32; 2]>,
}

/// Geometry of a `ViewNode::Range` scrub control.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RangeShape {
    Arc {
        center: [f32; 2],
        radius: f32,
        start_deg: f32,
        sweep_deg: f32,
        width: f32,
    },
    Bar {
        width: f32,
        height: f32,
        #[serde(default)]
        radius: Option<f32>,
    },
}

impl RangeShape {
    pub fn as_arc_spec(&self) -> Option<ArcSpec> {
        match *self {
            Self::Arc {
                center,
                radius,
                start_deg,
                sweep_deg,
                width,
            } => Some(ArcSpec {
                center,
                radius,
                start_deg,
                sweep_deg,
                width,
            }),
            Self::Bar { .. } => None,
        }
    }
}

/// Optional explicit hit/visual shape for a `ViewNode::Button`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ButtonShape {
    Circle {
        center: [f32; 2],
        radius: f32,
    },
    Rect {
        width: f32,
        height: f32,
        #[serde(default)]
        radius: Option<f32>,
    },
}

/// Host-driven rotation clock for `ViewNode::SvgDecor` (zero per-frame Wasm wakeups).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "clock", rename_all = "snake_case", deny_unknown_fields)]
pub enum DecorClock {
    Static,
    EffectivePlaybackTime { period_secs: f32 },
    MediaPosition { start_deg: f32, end_deg: f32 },
}

impl DecorClock {
    /// Computes rotation angle in degrees from host playback clocks.
    pub fn angle_deg(&self, effective_playback_secs: f64, position_ratio: f64) -> f32 {
        match *self {
            Self::Static => 0.0,
            Self::EffectivePlaybackTime { period_secs } => {
                if !period_secs.is_finite()
                    || period_secs <= 0.0
                    || !effective_playback_secs.is_finite()
                {
                    return 0.0;
                }
                let period = f64::from(period_secs);
                ((effective_playback_secs.rem_euclid(period) / period) * 360.0) as f32
            }
            Self::MediaPosition { start_deg, end_deg } => {
                if !start_deg.is_finite() || !end_deg.is_finite() {
                    return 0.0;
                }
                let t = if position_ratio.is_finite() {
                    position_ratio.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                start_deg + (end_deg - start_deg) * (t as f32)
            }
        }
    }
}

fn default_decor_opacity() -> f32 {
    1.0
}

fn default_decor_stroke_width() -> f32 {
    1.0
}

/// Strictly non-interactive vector primitives for Wasm `HostCommand::SetWorkbenchRegion`.
/// Contains ZERO buttons, actions, links, or arbitrary text/URLs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DecorNode {
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        width: f32,
        color: Color,
        #[serde(default = "default_decor_opacity")]
        opacity: f32,
    },
    Arc {
        center: [f32; 2],
        radius: f32,
        start_deg: f32,
        sweep_deg: f32,
        width: f32,
        color: Color,
        #[serde(default = "default_decor_opacity")]
        opacity: f32,
    },
    Circle {
        center: [f32; 2],
        radius: f32,
        #[serde(default)]
        fill: Option<Color>,
        #[serde(default)]
        stroke: Option<Color>,
        #[serde(default = "default_decor_stroke_width")]
        width: f32,
        #[serde(default = "default_decor_opacity")]
        opacity: f32,
    },
    Polyline {
        points: Vec<[f32; 2]>,
        width: f32,
        color: Color,
        #[serde(default)]
        closed: bool,
        #[serde(default = "default_decor_opacity")]
        opacity: f32,
    },
}

/// Validates a batch of Wasm-supplied non-interactive [`DecorNode`] primitives.
pub fn validate_decor_nodes(nodes: &[DecorNode]) -> Result<(), &'static str> {
    if nodes.len() > WORKBENCH_MAX_DECOR_NODES {
        return Err("too many decor nodes");
    }
    for node in nodes {
        match node {
            DecorNode::Line {
                x1,
                y1,
                x2,
                y2,
                width,
                color,
                opacity,
            } => {
                if !(*x1).is_finite()
                    || !(*y1).is_finite()
                    || !(*x2).is_finite()
                    || !(*y2).is_finite()
                    || !valid_pos_finite(*width, MAX_STROKE_WIDTH)
                    || !valid_unit_finite(*opacity)
                    || !valid_color(color)
                {
                    return Err("invalid decor line");
                }
            }
            DecorNode::Arc {
                center,
                radius,
                start_deg,
                sweep_deg,
                width,
                color,
                opacity,
            } => {
                if !valid_point(*center)
                    || !valid_pos_finite(*radius, MAX_CANVAS_EXTENT)
                    || !(*start_deg).is_finite()
                    || start_deg.abs() > 720.0
                    || !(*sweep_deg).is_finite()
                    || *sweep_deg == 0.0
                    || sweep_deg.abs() > 360.0
                    || !valid_pos_finite(*width, MAX_STROKE_WIDTH)
                    || !valid_unit_finite(*opacity)
                    || !valid_color(color)
                {
                    return Err("invalid decor arc");
                }
            }
            DecorNode::Circle {
                center,
                radius,
                fill,
                stroke,
                width,
                opacity,
            } => {
                if !valid_point(*center)
                    || !valid_pos_finite(*radius, MAX_CANVAS_EXTENT)
                    || (fill.is_none() && stroke.is_none())
                    || !valid_pos_finite(*width, MAX_STROKE_WIDTH)
                    || !valid_unit_finite(*opacity)
                    || !fill.as_ref().is_none_or(valid_color)
                    || !stroke.as_ref().is_none_or(valid_color)
                {
                    return Err("invalid decor circle");
                }
            }
            DecorNode::Polyline {
                points,
                width,
                color,
                opacity,
                ..
            } => {
                if points.len() < 2
                    || points.len() > WORKBENCH_MAX_POLYLINE_POINTS
                    || !points.iter().all(|p| valid_point(*p))
                    || !valid_pos_finite(*width, MAX_STROKE_WIDTH)
                    || !valid_unit_finite(*opacity)
                    || !valid_color(color)
                {
                    return Err("invalid decor polyline");
                }
            }
        }
    }
    Ok(())
}

/// Top-level declarative workbench view JSON document (`assets/*.json`).
/// Serializes transparently as the root [`ViewNode`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WorkbenchViewDoc {
    pub root: ViewNode,
}

impl WorkbenchViewDoc {
    pub fn new(root: ViewNode) -> Self {
        Self { root }
    }

    pub fn validate(
        &self,
        file: &str,
        ctx: &WorkbenchValidationContext,
    ) -> Result<DerivedWorkbenchScope, Vec<WorkbenchDiagnostic>> {
        validate_workbench_view(file, &self.root, ctx)
    }
}

impl From<ViewNode> for WorkbenchViewDoc {
    fn from(root: ViewNode) -> Self {
        Self { root }
    }
}

/// Declarative workbench view tree node.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ViewNode {
    Canvas {
        #[serde(default)]
        id: Option<String>,
        size: [f32; 2],
        #[serde(default)]
        background: Option<Color>,
        #[serde(default)]
        children: Vec<ViewNode>,
    },
    Flow {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        direction: FlowDirection,
        #[serde(default)]
        compact_below: Option<f32>,
        #[serde(default)]
        gap: Option<f32>,
        #[serde(default)]
        padding: Option<f32>,
        #[serde(default)]
        background: Option<Color>,
        #[serde(default)]
        children: Vec<ViewNode>,
    },
    Pages {
        #[serde(default)]
        id: Option<String>,
        start: String,
        #[serde(default)]
        children: Vec<ViewNode>,
    },
    List {
        id: String,
        bind: ViewBinding,
        item: Box<ViewNode>,
    },
    Grid {
        id: String,
        bind: ViewBinding,
        min_column_width: f32,
        #[serde(default)]
        gap: f32,
        #[serde(default)]
        prefetch_rows: Option<u8>,
        item: Box<ViewNode>,
    },
    Range {
        id: String,
        bind: ViewBinding,
        action: ViewAction,
        step: f64,
        shape: RangeShape,
        #[serde(default)]
        hit_width: Option<f32>,
        #[serde(default)]
        track: Option<Color>,
        #[serde(default)]
        fill: Option<Color>,
        #[serde(default)]
        label: Option<TextSpec>,
    },
    Button {
        id: String,
        action: ViewAction,
        #[serde(default)]
        target: Option<String>,
        #[serde(default)]
        label: Option<TextSpec>,
        #[serde(default)]
        image: Option<ImageBindSpec>,
        #[serde(default)]
        shape: Option<ButtonShape>,
        #[serde(default)]
        fill: Option<Color>,
        #[serde(default)]
        foreground: Option<Color>,
        #[serde(default)]
        icon: Option<String>,
    },
    Text {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        bind: Option<ViewBinding>,
        #[serde(default)]
        value: Option<String>,
        #[serde(default)]
        message_key: Option<String>,
        #[serde(default)]
        format: Option<TextFormat>,
        #[serde(default)]
        center: Option<[f32; 2]>,
        #[serde(default)]
        foreground: Option<Color>,
        #[serde(default)]
        font_size: Option<f32>,
    },
    Viewport {
        id: String,
    },
    Slot {
        id: String,
        accept: String,
    },
    Region {
        id: String,
        #[serde(default)]
        fallback: Vec<ViewNode>,
    },
    SvgDecor {
        #[serde(default)]
        id: Option<String>,
        asset: String,
        #[serde(default)]
        center: Option<[f32; 2]>,
        #[serde(default)]
        size: Option<[f32; 2]>,
        #[serde(default)]
        tint: Option<Color>,
        #[serde(default)]
        rotate_clock: Option<DecorClock>,
    },
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        width: f32,
        color: Color,
    },
}

impl ViewNode {
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Canvas { id, .. }
            | Self::Flow { id, .. }
            | Self::Pages { id, .. }
            | Self::Text { id, .. }
            | Self::SvgDecor { id, .. } => id.as_deref(),
            Self::List { id, .. }
            | Self::Grid { id, .. }
            | Self::Range { id, .. }
            | Self::Button { id, .. }
            | Self::Viewport { id }
            | Self::Slot { id, .. }
            | Self::Region { id, .. } => Some(id.as_str()),
            Self::Line { .. } => None,
        }
    }
}

/// Validation context supplied by the host or packager CLI when validating a workbench view.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkbenchValidationContext {
    /// `true` when validating an auxiliary window or component-slot view rather than the main
    /// workbench view.
    pub is_auxiliary: bool,
    /// Auxiliary window IDs declared in `WorkbenchSpec.auxiliary`.
    pub auxiliary_ids: BTreeSet<String>,
    /// Optional packaged asset inventory (`assets/...`) used to verify `SvgDecor.asset` existence.
    pub available_assets: Option<BTreeSet<String>>,
    /// Optional default locale message keys used to verify `message_key` references.
    pub default_locale_keys: Option<BTreeSet<String>>,
}

/// Structured diagnostic produced by [`validate_workbench_view`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkbenchDiagnostic {
    pub file: String,
    pub path: String,
    pub code: &'static str,
    pub message: String,
}

impl fmt::Display for WorkbenchDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}: [{}] {}",
            self.file, self.path, self.code, self.message
        )
    }
}

/// Derived read/action/region summary computed by [`validate_workbench_view`] for the
/// host's native install/activation consent UI.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DerivedWorkbenchScope {
    pub bindings: BTreeSet<ViewBinding>,
    pub actions: BTreeSet<ViewAction>,
    pub auxiliary_targets: BTreeSet<String>,
    pub region_ids: BTreeSet<String>,
    pub slot_accepts: BTreeSet<String>,
    pub has_viewport: bool,
    pub node_count: usize,
}

struct Validator<'a> {
    file: &'a str,
    ctx: &'a WorkbenchValidationContext,
    diagnostics: Vec<WorkbenchDiagnostic>,
    scope: DerivedWorkbenchScope,
    region_ids: BTreeSet<String>,
    reported_max_nodes: bool,
}

impl<'a> Validator<'a> {
    fn err(&mut self, path: &str, code: &'static str, message: impl Into<String>) {
        self.diagnostics.push(WorkbenchDiagnostic {
            file: self.file.to_owned(),
            path: path.to_owned(),
            code,
            message: message.into(),
        });
    }

    fn check_opt_id(&mut self, path: &str, id: Option<&str>) {
        if let Some(raw) = id
            && !is_valid_id(raw)
        {
            self.err(path, "invalid_id", format!("invalid node id `{raw}`"));
        }
    }

    fn check_interactive_id(&mut self, path: &str, id: &str, page_ids: &mut BTreeSet<String>) {
        if !is_valid_id(id) {
            self.err(path, "invalid_id", format!("invalid interactive id `{id}`"));
            return;
        }
        if !page_ids.insert(id.to_owned()) {
            self.err(
                path,
                "duplicate_id",
                format!("duplicate interactive id `{id}` within the same view/page"),
            );
        }
    }

    fn check_opt_color(&mut self, path: &str, field: &str, color: Option<&Color>) {
        if let Some(c) = color
            && !valid_color(c)
        {
            self.err(path, "invalid_color", format!("invalid color in `{field}`"));
        }
    }

    fn check_text_spec(&mut self, path: &str, spec: &TextSpec, in_item: bool) {
        if spec.bind.is_none() && spec.value.is_none() && spec.message_key.is_none() {
            self.err(
                path,
                "empty_text_spec",
                "text spec must specify at least one of `bind`, `value`, or `message_key`",
            );
        }
        if let Some(bind) = spec.bind {
            self.check_text_binding(path, bind, in_item);
        }
        if let Some(val) = &spec.value {
            self.check_text_literal(path, val);
        }
        if let Some(key) = &spec.message_key {
            self.check_message_key(path, key);
        }
    }

    fn check_text_binding(&mut self, path: &str, bind: ViewBinding, in_item: bool) {
        if bind.is_collection() || bind.is_image() {
            self.err(
                path,
                "invalid_text_binding",
                format!("binding `{}` cannot be rendered as text", bind.as_str()),
            );
            return;
        }
        if bind.is_item_scoped() && !in_item {
            self.err(
                path,
                "item_binding_outside_template",
                format!(
                    "item-scoped binding `{}` is only valid inside `list.item` or `grid.item`",
                    bind.as_str()
                ),
            );
            return;
        }
        self.scope.bindings.insert(bind);
    }

    fn check_text_literal(&mut self, path: &str, val: &str) {
        if val.len() > MAX_TEXT_VALUE_BYTES || has_disallowed_single_line_char(val) {
            self.err(
                path,
                "invalid_text_value",
                "text value exceeds 256 bytes or contains disallowed control/bidi characters",
            );
        }
    }

    fn check_message_key(&mut self, path: &str, key: &str) {
        if !is_valid_id(key) {
            self.err(
                path,
                "invalid_locale_key",
                format!("invalid locale message key `{key}`"),
            );
            return;
        }
        if let Some(default_keys) = &self.ctx.default_locale_keys
            && !default_keys.contains(key)
        {
            self.err(
                path,
                "missing_locale_key",
                format!("message_key `{key}` not found in default locale catalog"),
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn visit(
        &mut self,
        node: &ViewNode,
        path: &str,
        depth: usize,
        in_item: bool,
        in_region_fallback: bool,
        enclosing_pages: &[BTreeSet<String>],
        page_ids: &mut BTreeSet<String>,
    ) -> usize {
        self.scope.node_count += 1;
        if self.scope.node_count > WORKBENCH_MAX_NODES {
            if !self.reported_max_nodes {
                self.reported_max_nodes = true;
                self.err(
                    path,
                    "max_nodes",
                    format!("view exceeds maximum node count of {WORKBENCH_MAX_NODES}"),
                );
            }
            return 0;
        }
        if depth > WORKBENCH_MAX_DEPTH {
            self.err(
                path,
                "max_depth",
                format!("view exceeds maximum nesting depth of {WORKBENCH_MAX_DEPTH}"),
            );
            return 0;
        }

        match node {
            ViewNode::Canvas {
                id,
                size,
                background,
                children,
            } => {
                if in_region_fallback {
                    self.err(
                        path,
                        "container_in_region",
                        "`canvas` is forbidden inside decorative `region.fallback`",
                    );
                }
                self.check_opt_id(path, id.as_deref());
                if !valid_pos_finite(size[0], MAX_CANVAS_EXTENT)
                    || !valid_pos_finite(size[1], MAX_CANVAS_EXTENT)
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        "canvas size must be finite and > 0 (<= 4096)",
                    );
                }
                self.check_opt_color(path, "background", background.as_ref());
                let mut viewports = 0usize;
                for (idx, child) in children.iter().enumerate() {
                    let child_path = format!("{path}.children[{idx}]");
                    viewports += self.visit(
                        child,
                        &child_path,
                        depth + 1,
                        in_item,
                        in_region_fallback,
                        enclosing_pages,
                        page_ids,
                    );
                }
                if viewports > 1 {
                    self.err(
                        path,
                        "duplicate_viewport",
                        "at most one viewport may be active simultaneously in a layout",
                    );
                }
                viewports
            }
            ViewNode::Flow {
                id,
                direction: _,
                compact_below,
                gap,
                padding,
                background,
                children,
            } => {
                if in_region_fallback {
                    self.err(
                        path,
                        "container_in_region",
                        "`flow` is forbidden inside decorative `region.fallback`",
                    );
                }
                self.check_opt_id(path, id.as_deref());
                if let Some(cb) = compact_below
                    && !valid_pos_finite(*cb, MAX_CANVAS_EXTENT)
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        "flow compact_below must be finite and > 0",
                    );
                }
                if let Some(g) = gap
                    && !valid_non_neg_finite(*g, 512.0)
                {
                    self.err(path, "invalid_geometry", "flow gap must be finite and >= 0");
                }
                if let Some(p) = padding
                    && !valid_non_neg_finite(*p, 512.0)
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        "flow padding must be finite and >= 0",
                    );
                }
                self.check_opt_color(path, "background", background.as_ref());
                let mut viewports = 0usize;
                for (idx, child) in children.iter().enumerate() {
                    let child_path = format!("{path}.children[{idx}]");
                    viewports += self.visit(
                        child,
                        &child_path,
                        depth + 1,
                        in_item,
                        in_region_fallback,
                        enclosing_pages,
                        page_ids,
                    );
                }
                if viewports > 1 {
                    self.err(
                        path,
                        "duplicate_viewport",
                        "at most one viewport may be active simultaneously in a layout",
                    );
                }
                viewports
            }
            ViewNode::Pages {
                id,
                start,
                children,
            } => {
                if in_region_fallback {
                    self.err(
                        path,
                        "container_in_region",
                        "`pages` is forbidden inside decorative `region.fallback`",
                    );
                }
                if in_item {
                    self.err(
                        path,
                        "pages_in_template",
                        "`pages` is forbidden inside repeating `list.item` or `grid.item`",
                    );
                }
                self.check_opt_id(path, id.as_deref());
                if children.is_empty() {
                    self.err(
                        path,
                        "empty_pages",
                        "pages container must declare at least one child page",
                    );
                    return 0;
                }
                let mut child_page_ids = BTreeSet::new();
                for (idx, child) in children.iter().enumerate() {
                    let child_path = format!("{path}.children[{idx}]");
                    match child.id() {
                        Some(pid) if is_valid_id(pid) => {
                            if !child_page_ids.insert(pid.to_owned()) {
                                self.err(
                                    &child_path,
                                    "duplicate_page_id",
                                    format!("duplicate page id `{pid}` in pages container"),
                                );
                            }
                        }
                        Some(pid) => {
                            self.err(
                                &child_path,
                                "invalid_page_id",
                                format!("invalid page id `{pid}`"),
                            );
                        }
                        None => {
                            self.err(
                                &child_path,
                                "missing_page_id",
                                "direct child of `pages` must declare a valid `id`",
                            );
                        }
                    }
                }
                if !is_valid_id(start) || !child_page_ids.contains(start) {
                    self.err(
                        path,
                        "unknown_pages_start",
                        format!("pages.start `{start}` does not match any child page id"),
                    );
                }
                let mut next_enclosing = enclosing_pages.to_vec();
                next_enclosing.push(child_page_ids);
                let mut max_viewports = 0usize;
                for (idx, child) in children.iter().enumerate() {
                    let child_path = format!("{path}.children[{idx}]");
                    let mut child_scope_ids = page_ids.clone();
                    let child_vp = self.visit(
                        child,
                        &child_path,
                        depth + 1,
                        in_item,
                        in_region_fallback,
                        &next_enclosing,
                        &mut child_scope_ids,
                    );
                    max_viewports = max_viewports.max(child_vp);
                }
                max_viewports
            }
            ViewNode::List { id, bind, item } => {
                if in_region_fallback {
                    self.err(
                        path,
                        "interactive_in_region",
                        "interactive collection `list` is forbidden inside decorative `region.fallback`",
                    );
                }
                if in_item {
                    self.err(
                        path,
                        "collection_in_template",
                        "repeating collection `list` is forbidden inside `list.item` or `grid.item`",
                    );
                }
                self.check_interactive_id(path, id, page_ids);
                if !bind.is_collection() {
                    self.err(
                        path,
                        "invalid_collection_binding",
                        format!(
                            "list `{id}` must bind to `media.sources` or `source.entries`, got `{}`",
                            bind.as_str()
                        ),
                    );
                } else {
                    self.scope.bindings.insert(*bind);
                }
                let item_path = format!("{path}.item");
                let mut item_ids = BTreeSet::new();
                self.visit(
                    item,
                    &item_path,
                    depth + 1,
                    true,
                    in_region_fallback,
                    enclosing_pages,
                    &mut item_ids,
                )
            }
            ViewNode::Grid {
                id,
                bind,
                min_column_width,
                gap,
                prefetch_rows,
                item,
            } => {
                if in_region_fallback {
                    self.err(
                        path,
                        "interactive_in_region",
                        "interactive collection `grid` is forbidden inside decorative `region.fallback`",
                    );
                }
                if in_item {
                    self.err(
                        path,
                        "collection_in_template",
                        "repeating collection `grid` is forbidden inside `list.item` or `grid.item`",
                    );
                }
                self.check_interactive_id(path, id, page_ids);
                if !bind.is_collection() {
                    self.err(
                        path,
                        "invalid_collection_binding",
                        format!(
                            "grid `{id}` must bind to `media.sources` or `source.entries`, got `{}`",
                            bind.as_str()
                        ),
                    );
                } else {
                    self.scope.bindings.insert(*bind);
                }
                if !min_column_width.is_finite()
                    || *min_column_width < WORKBENCH_MIN_GRID_COLUMN_WIDTH
                    || *min_column_width > 2048.0
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        "grid min_column_width must be finite and in 48..=2048",
                    );
                }
                if !valid_non_neg_finite(*gap, 256.0) {
                    self.err(path, "invalid_geometry", "grid gap must be finite and >= 0");
                }
                if let Some(p) = prefetch_rows
                    && *p > WORKBENCH_MAX_PREFETCH_ROWS
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        format!("grid prefetch_rows must be <= {WORKBENCH_MAX_PREFETCH_ROWS}"),
                    );
                }
                let item_path = format!("{path}.item");
                let mut item_ids = BTreeSet::new();
                self.visit(
                    item,
                    &item_path,
                    depth + 1,
                    true,
                    in_region_fallback,
                    enclosing_pages,
                    &mut item_ids,
                )
            }
            ViewNode::Range {
                id,
                bind,
                action,
                step,
                shape,
                hit_width,
                track,
                fill,
                label,
            } => {
                if in_region_fallback {
                    self.err(
                        path,
                        "interactive_in_region",
                        "interactive `range` is forbidden inside decorative `region.fallback`",
                    );
                }
                self.check_interactive_id(path, id, page_ids);
                if *bind != ViewBinding::PlaybackPosition {
                    self.err(
                        path,
                        "invalid_range_binding",
                        format!(
                            "range `{id}` requires `playback.position` binding, got `{}`",
                            bind.as_str()
                        ),
                    );
                } else {
                    self.scope.bindings.insert(*bind);
                }
                if *action != ViewAction::SeekAbsolute {
                    self.err(
                        path,
                        "invalid_range_action",
                        format!("range `{id}` requires `seek_absolute` action"),
                    );
                } else {
                    self.scope.actions.insert(*action);
                }
                if !step.is_finite() || *step <= 0.0 || *step > 3600.0 {
                    self.err(
                        path,
                        "invalid_geometry",
                        "range step must be finite and > 0 (<= 3600)",
                    );
                }
                match shape {
                    RangeShape::Arc {
                        center,
                        radius,
                        start_deg,
                        sweep_deg,
                        width,
                    } => {
                        if !valid_point(*center)
                            || !valid_pos_finite(*radius, 2048.0)
                            || !start_deg.is_finite()
                            || start_deg.abs() > 720.0
                            || !sweep_deg.is_finite()
                            || *sweep_deg == 0.0
                            || sweep_deg.abs() > 360.0
                            || !valid_pos_finite(*width, MAX_STROKE_WIDTH)
                        {
                            self.err(
                                path,
                                "invalid_geometry",
                                "range arc requires finite center, radius > 0, width > 0, and non-zero sweep_deg in -360..=360",
                            );
                        }
                    }
                    RangeShape::Bar {
                        width,
                        height,
                        radius,
                    } => {
                        if !valid_pos_finite(*width, MAX_CANVAS_EXTENT)
                            || !valid_pos_finite(*height, 512.0)
                            || radius.is_some_and(|r| !valid_non_neg_finite(r, 256.0))
                        {
                            self.err(
                                path,
                                "invalid_geometry",
                                "range bar requires finite width > 0, height > 0, and radius >= 0",
                            );
                        }
                    }
                }
                if let Some(hw) = hit_width
                    && !valid_pos_finite(*hw, MAX_STROKE_WIDTH)
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        "range hit_width must be finite and > 0",
                    );
                }
                self.check_opt_color(path, "track", track.as_ref());
                self.check_opt_color(path, "fill", fill.as_ref());
                if let Some(lbl) = label {
                    let lbl_path = format!("{path}.label");
                    self.check_text_spec(&lbl_path, lbl, in_item);
                }
                0
            }
            ViewNode::Button {
                id,
                action,
                target,
                label,
                image,
                shape,
                fill,
                foreground,
                icon,
            } => {
                if in_region_fallback {
                    self.err(
                        path,
                        "interactive_in_region",
                        "interactive `button` is forbidden inside decorative `region.fallback`",
                    );
                }
                self.check_interactive_id(path, id, page_ids);
                if *action == ViewAction::SeekAbsolute {
                    self.err(
                        path,
                        "button_seek_absolute",
                        "button cannot use `seek_absolute`; use `range` instead",
                    );
                } else {
                    self.scope.actions.insert(*action);
                }
                match action {
                    ViewAction::OpenAuxiliary => {
                        if self.ctx.is_auxiliary {
                            self.err(
                                path,
                                "auxiliary_nested_open",
                                "`open_auxiliary` is forbidden inside auxiliary views",
                            );
                        }
                        match target.as_deref() {
                            Some(aux_id) if self.ctx.auxiliary_ids.contains(aux_id) => {
                                self.scope.auxiliary_targets.insert(aux_id.to_owned());
                            }
                            Some(aux_id) => {
                                self.err(
                                    path,
                                    "unknown_auxiliary_target",
                                    format!(
                                        "`open_auxiliary` target `{aux_id}` is not declared in workbench.auxiliary"
                                    ),
                                );
                            }
                            None => {
                                self.err(
                                    path,
                                    "missing_auxiliary_target",
                                    "`open_auxiliary` requires `target` referencing workbench.auxiliary",
                                );
                            }
                        }
                    }
                    ViewAction::NavigateTo => match target.as_deref() {
                        Some(page_id) if resolves_enclosing_page(enclosing_pages, page_id) => {}
                        Some(page_id) => {
                            self.err(
                                path,
                                "unknown_page_target",
                                format!(
                                    "`navigate_to` target `{page_id}` does not match any page in enclosing `pages`"
                                ),
                            );
                        }
                        None => {
                            self.err(
                                path,
                                "missing_page_target",
                                "`navigate_to` requires a `target` page id in enclosing `pages`",
                            );
                        }
                    },
                    a if a.is_page_navigation() => {
                        if let Some(page_id) = target.as_deref()
                            && !resolves_enclosing_page(enclosing_pages, page_id)
                        {
                            self.err(
                                path,
                                "unknown_page_target",
                                format!(
                                    "action target `{page_id}` does not match any page in enclosing `pages`"
                                ),
                            );
                        }
                    }
                    _ => {
                        if target.is_some() {
                            self.err(
                                path,
                                "unexpected_action_target",
                                "this button action does not accept a `target`",
                            );
                        }
                    }
                }
                if let Some(lbl) = label {
                    let lbl_path = format!("{path}.label");
                    self.check_text_spec(&lbl_path, lbl, in_item);
                }
                if let Some(img) = image {
                    let img_path = format!("{path}.image");
                    if !img.bind.is_image() {
                        self.err(
                            &img_path,
                            "invalid_image_binding",
                            format!(
                                "image requires `item.thumbnail` binding, got `{}`",
                                img.bind.as_str()
                            ),
                        );
                    } else if !in_item {
                        self.err(
                            &img_path,
                            "item_binding_outside_template",
                            "`item.thumbnail` is only valid inside `list.item` or `grid.item`",
                        );
                    } else {
                        self.scope.bindings.insert(img.bind);
                    }
                    if let Some([aw, ah]) = img.aspect
                        && (aw == 0
                            || ah == 0
                            || aw > 4096
                            || ah > 4096
                            || u64::from(aw) > u64::from(ah) * 64
                            || u64::from(ah) > u64::from(aw) * 64)
                    {
                        self.err(
                            &img_path,
                            "invalid_geometry",
                            "image aspect ratio components must be in 1..=4096 with ratio <= 64:1",
                        );
                    }
                }
                if let Some(btn_shape) = shape {
                    match btn_shape {
                        ButtonShape::Circle { center, radius } => {
                            if !valid_point(*center) || !valid_pos_finite(*radius, 2048.0) {
                                self.err(
                                    path,
                                    "invalid_geometry",
                                    "circle button requires finite center and radius > 0",
                                );
                            }
                        }
                        ButtonShape::Rect {
                            width,
                            height,
                            radius,
                        } => {
                            if !valid_pos_finite(*width, MAX_CANVAS_EXTENT)
                                || !valid_pos_finite(*height, 2048.0)
                                || radius.is_some_and(|r| !valid_non_neg_finite(r, 256.0))
                            {
                                self.err(
                                    path,
                                    "invalid_geometry",
                                    "rect button requires finite width > 0, height > 0, and radius >= 0",
                                );
                            }
                        }
                    }
                }
                self.check_opt_color(path, "fill", fill.as_ref());
                self.check_opt_color(path, "foreground", foreground.as_ref());
                if let Some(ic) = icon
                    && !is_valid_id(ic)
                {
                    self.err(path, "invalid_icon", format!("invalid button icon `{ic}`"));
                }
                0
            }
            ViewNode::Text {
                id,
                bind,
                value,
                message_key,
                format: _,
                center,
                foreground,
                font_size,
            } => {
                self.check_opt_id(path, id.as_deref());
                if bind.is_none() && value.is_none() && message_key.is_none() {
                    self.err(
                        path,
                        "empty_text",
                        "text node must specify at least one of `bind`, `value`, or `message_key`",
                    );
                }
                if let Some(b) = bind {
                    self.check_text_binding(path, *b, in_item);
                }
                if let Some(v) = value {
                    self.check_text_literal(path, v);
                }
                if let Some(k) = message_key {
                    self.check_message_key(path, k);
                }
                if let Some(c) = center
                    && !valid_point(*c)
                {
                    self.err(path, "invalid_geometry", "text center must be finite");
                }
                self.check_opt_color(path, "foreground", foreground.as_ref());
                if let Some(sz) = font_size
                    && (!sz.is_finite() || !(6.0..=160.0).contains(sz))
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        "text font_size must be finite and in 6..=160",
                    );
                }
                0
            }
            ViewNode::Viewport { id } => {
                self.check_interactive_id(path, id, page_ids);
                if self.ctx.is_auxiliary {
                    self.err(
                        path,
                        "auxiliary_viewport_forbidden",
                        "auxiliary views cannot contain a `viewport`",
                    );
                    return 0;
                }
                if in_item {
                    self.err(
                        path,
                        "viewport_in_template",
                        "`viewport` is forbidden inside repeating `list.item` or `grid.item`",
                    );
                    return 0;
                }
                if in_region_fallback {
                    self.err(
                        path,
                        "viewport_in_region",
                        "`viewport` is forbidden inside decorative `region.fallback`",
                    );
                    return 0;
                }
                self.scope.has_viewport = true;
                1
            }
            ViewNode::Slot { id, accept } => {
                if self.ctx.is_auxiliary {
                    self.err(
                        path,
                        "auxiliary_slot_forbidden",
                        "`slot` is forbidden inside auxiliary or component-slot views",
                    );
                }
                if in_region_fallback {
                    self.err(
                        path,
                        "slot_in_region",
                        "`slot` is forbidden inside decorative `region.fallback`",
                    );
                }
                if in_item {
                    self.err(
                        path,
                        "slot_in_template",
                        "`slot` is forbidden inside repeating `list.item` or `grid.item`",
                    );
                }
                self.check_interactive_id(path, id, page_ids);
                if !is_valid_id(accept) {
                    self.err(
                        path,
                        "invalid_slot_accept",
                        format!("invalid slot accept contract `{accept}`"),
                    );
                } else if !self.ctx.is_auxiliary && !in_region_fallback && !in_item {
                    self.scope.slot_accepts.insert(accept.clone());
                }
                0
            }
            ViewNode::Region { id, fallback } => {
                if in_region_fallback {
                    self.err(
                        path,
                        "nested_region_forbidden",
                        "nested `region` is forbidden inside decorative `region.fallback`",
                    );
                }
                self.check_interactive_id(path, id, page_ids);
                if is_valid_id(id) {
                    if !self.region_ids.insert(id.clone()) {
                        self.err(
                            path,
                            "duplicate_region_id",
                            format!("duplicate region id `{id}` across workbench view"),
                        );
                    } else {
                        self.scope.region_ids.insert(id.clone());
                    }
                }
                let mut viewports = 0usize;
                for (idx, child) in fallback.iter().enumerate() {
                    let fb_path = format!("{path}.fallback[{idx}]");
                    viewports += self.visit(
                        child,
                        &fb_path,
                        depth + 1,
                        in_item,
                        true,
                        enclosing_pages,
                        page_ids,
                    );
                }
                viewports
            }
            ViewNode::SvgDecor {
                id,
                asset,
                center,
                size,
                tint,
                rotate_clock,
            } => {
                self.check_opt_id(path, id.as_deref());
                if !is_safe_asset_path(asset, ".svg") {
                    self.err(
                        path,
                        "unsafe_svg_asset",
                        format!("svg_decor asset `{asset}` must be a safe `assets/*.svg` path"),
                    );
                } else if let Some(available) = &self.ctx.available_assets
                    && !available.contains(asset)
                {
                    self.err(
                        path,
                        "missing_svg_asset",
                        format!("svg_decor asset `{asset}` does not exist in package"),
                    );
                }
                if let Some(c) = center
                    && !valid_point(*c)
                {
                    self.err(path, "invalid_geometry", "svg_decor center must be finite");
                }
                if let Some(s) = size
                    && (!valid_pos_finite(s[0], 2048.0) || !valid_pos_finite(s[1], 2048.0))
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        "svg_decor size must be finite and > 0 (<= 2048)",
                    );
                }
                self.check_opt_color(path, "tint", tint.as_ref());
                if let Some(clock) = rotate_clock {
                    match clock {
                        DecorClock::Static => {}
                        DecorClock::EffectivePlaybackTime { period_secs } => {
                            if !valid_pos_finite(*period_secs, 86_400.0) {
                                self.err(
                                    path,
                                    "invalid_geometry",
                                    "effective_playback_time period_secs must be finite and > 0",
                                );
                            }
                        }
                        DecorClock::MediaPosition { start_deg, end_deg } => {
                            if !start_deg.is_finite()
                                || !end_deg.is_finite()
                                || start_deg.abs() > 720.0
                                || end_deg.abs() > 720.0
                                || (end_deg - start_deg).abs() > 720.0
                            {
                                self.err(
                                    path,
                                    "invalid_geometry",
                                    "media_position clock degrees must be finite and bounded",
                                );
                            }
                        }
                    }
                }
                0
            }
            ViewNode::Line {
                x1,
                y1,
                x2,
                y2,
                width,
                color,
            } => {
                if !x1.is_finite()
                    || !y1.is_finite()
                    || !x2.is_finite()
                    || !y2.is_finite()
                    || !valid_pos_finite(*width, MAX_STROKE_WIDTH)
                {
                    self.err(
                        path,
                        "invalid_geometry",
                        "line coordinates must be finite and width > 0",
                    );
                }
                if !valid_color(color) {
                    self.err(path, "invalid_color", "invalid color in line");
                }
                0
            }
        }
    }
}

fn resolves_enclosing_page(enclosing_pages: &[BTreeSet<String>], page_id: &str) -> bool {
    enclosing_pages
        .iter()
        .rev()
        .any(|pages| pages.contains(page_id))
}

fn valid_point(p: [f32; 2]) -> bool {
    p[0].is_finite() && p[1].is_finite()
}

fn valid_pos_finite(v: f32, max: f32) -> bool {
    v.is_finite() && v > 0.0 && v <= max
}

fn valid_non_neg_finite(v: f32, max: f32) -> bool {
    v.is_finite() && v >= 0.0 && v <= max
}

fn valid_unit_finite(v: f32) -> bool {
    v.is_finite() && (0.0..=1.0).contains(&v)
}

fn valid_color(color: &Color) -> bool {
    match color {
        Color::Hex(hex) => is_valid_hex_color(hex),
        _ => true,
    }
}

/// Canonical declarative workbench view validator (shared by host loader and packager CLI).
pub fn validate_workbench_view(
    file: &str,
    root: &ViewNode,
    ctx: &WorkbenchValidationContext,
) -> Result<DerivedWorkbenchScope, Vec<WorkbenchDiagnostic>> {
    let mut validator = Validator {
        file,
        ctx,
        diagnostics: Vec::new(),
        scope: DerivedWorkbenchScope::default(),
        region_ids: BTreeSet::new(),
        reported_max_nodes: false,
    };
    let mut root_ids = BTreeSet::new();
    validator.visit(root, "root", 1, false, false, &[], &mut root_ids);
    if validator.diagnostics.is_empty() {
        Ok(validator.scope)
    } else {
        Err(validator.diagnostics)
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use serde::de::DeserializeOwned;

    fn assert_decode_exact<T: Serialize + DeserializeOwned>(raw: &str) -> T {
        let wire: serde_json::Value = serde_json::from_str(raw).expect("valid json");
        let value: T = serde_json::from_str(raw).expect("deserialize");
        let normalized = serde_json::to_value(&value).expect("serialize");
        fn known(input: &serde_json::Value, normalized: &serde_json::Value) -> bool {
            match (input, normalized) {
                (serde_json::Value::Object(a), serde_json::Value::Object(b)) => a
                    .iter()
                    .all(|(k, v)| b.get(k).is_some_and(|other| known(v, other))),
                (serde_json::Value::Array(a), serde_json::Value::Array(b)) => {
                    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| known(a, b))
                }
                _ => true,
            }
        }
        assert!(
            known(&wire, &normalized),
            "decode_exact parity failed: wire={wire}, normalized={normalized}"
        );
        value
    }

    #[test]
    fn workbench_spec_validates_window_bounds_icons_and_auxiliary() {
        let spec: WorkbenchSpec = assert_decode_exact(
            r#"{
                "view": "assets/main.json",
                "window": { "frame": "frameless", "initial_size": [240, 240] },
                "icons": { "play": "assets/icons/play.svg" },
                "auxiliary": [
                    { "id": "lyrics", "view": "assets/lyrics.json", "initial_size": [320, 480] }
                ]
            }"#,
        );
        assert!(spec.validate().is_ok());
        assert_eq!(spec.auxiliary_id_set(), BTreeSet::from(["lyrics".into()]));

        // Explicit empty defaults keep decode_exact key parity.
        let minimal: WorkbenchSpec = assert_decode_exact(
            r#"{"view":"assets/main.json","window":null,"icons":{},"auxiliary":[]}"#,
        );
        assert!(minimal.validate().is_ok());

        // Out-of-range initial sizes rejected.
        for bad_size in [[239, 240], [3841, 240], [240, 119], [240, 2161]] {
            let mut s = spec.clone();
            s.window = Some(WorkbenchWindowSpec {
                frame: None,
                initial_size: Some(bad_size),
            });
            assert!(s.validate().is_err(), "expected rejection for {bad_size:?}");
        }

        // Unsafe asset paths and duplicate auxiliary IDs rejected.
        let mut bad_path = spec.clone();
        bad_path.view = "../escape.json".into();
        assert!(bad_path.validate().is_err());

        let mut bad_icon = spec.clone();
        bad_icon
            .icons
            .insert("play".into(), "assets/play.png".into());
        assert!(bad_icon.validate().is_err());

        let mut dup_aux = spec.clone();
        dup_aux.auxiliary.push(AuxiliaryWindowSpec {
            id: "lyrics".into(),
            view: "assets/other.json".into(),
            initial_size: None,
        });
        assert!(dup_aux.validate().is_err());

        // Unknown fields rejected.
        assert!(
            serde_json::from_str::<WorkbenchSpec>(r#"{"view":"assets/main.json","extra":true}"#)
                .is_err()
        );
    }

    #[test]
    fn arc_spec_hit_test_and_drag_match_issue_269_section_06_5() {
        let arc = ArcSpec {
            center: [120.0, 120.0],
            radius: 96.0,
            start_deg: 135.0,
            sweep_deg: 270.0,
            width: 8.0,
        };
        let hit_width = 24.0;
        let duration_secs = 240.0;

        // Top of circle: (120, 24) -> 270 deg -> delta 135/270 = 0.5 -> 120s of 240s.
        assert!(arc.hit_test([120.0, 24.0], hit_width));
        let top = arc.sample_drag([120.0, 24.0], 0.0, None);
        assert!(!top.in_dead_zone);
        assert_eq!(top.locked_edge, None);
        assert!((top.ratio - 0.5).abs() < 1e-6);
        assert!((top.ratio * duration_secs - 120.0).abs() < 1e-4);

        // Right of circle: (216, 120) -> 0 deg -> delta 225/270 -> 200s of 240s.
        assert!(arc.hit_test([216.0, 120.0], hit_width));
        let right = arc.sample_drag([216.0, 120.0], top.ratio, None);
        assert!(!right.in_dead_zone);
        assert_eq!(right.locked_edge, None);
        assert!((right.ratio - (225.0 / 270.0)).abs() < 1e-6);
        assert!((right.ratio * duration_secs - 200.0).abs() < 1e-4);

        // Bottom 90 deg gap center: (120, 216) -> 90 deg -> outside hit!
        assert!(!arc.hit_test([120.0, 216.0], hit_width));

        // Center and radial outliers reject start hit.
        assert!(!arc.hit_test([120.0, 120.0], hit_width));
        assert!(!arc.hit_test([120.0, 24.0 - 13.0], hit_width));
        assert!(!arc.hit_test([120.0, 24.0 + 13.0], hit_width));

        // Drag crosses End (45 deg) into gap -> locks at End (1.0) even across gap & past Start.
        let deg_point = |deg: f32| -> [f32; 2] {
            let rad = deg.to_radians();
            [120.0 + 96.0 * rad.cos(), 120.0 + 96.0 * rad.sin()]
        };
        let enter_gap_end = arc.sample_drag(deg_point(60.0), 0.95, None);
        assert_eq!(enter_gap_end.locked_edge, Some(ArcEdge::End));
        assert!((enter_gap_end.ratio - 1.0).abs() < 1e-9);

        // Move across gap toward Start (120 deg) -> remains locked at End (1.0).
        let across_gap = arc.sample_drag(
            deg_point(120.0),
            enter_gap_end.ratio,
            enter_gap_end.locked_edge,
        );
        assert_eq!(across_gap.locked_edge, Some(ArcEdge::End));
        assert!((across_gap.ratio - 1.0).abs() < 1e-9);

        // Even wrapping past 135 deg to 145 deg stays locked to End until returning past End.
        let wrapped = arc.sample_drag(deg_point(145.0), across_gap.ratio, across_gap.locked_edge);
        assert_eq!(wrapped.locked_edge, Some(ArcEdge::End));
        assert!((wrapped.ratio - 1.0).abs() < 1e-9);

        // Returning past End (45 deg) to 30 deg unlocks cleanly!
        let unlocked = arc.sample_drag(deg_point(30.0), wrapped.ratio, wrapped.locked_edge);
        assert_eq!(unlocked.locked_edge, None);
        assert!((unlocked.ratio - (255.0 / 270.0)).abs() < 1e-6);

        // Symmetrically, crossing Start (135 deg) into gap locks to Start (0.0).
        let enter_gap_start = arc.sample_drag(deg_point(120.0), 0.05, None);
        assert_eq!(enter_gap_start.locked_edge, Some(ArcEdge::Start));
        assert_eq!(enter_gap_start.ratio, 0.0);
        let stay_start = arc.sample_drag(deg_point(60.0), 0.0, enter_gap_start.locked_edge);
        assert_eq!(stay_start.locked_edge, Some(ArcEdge::Start));
        assert_eq!(stay_start.ratio, 0.0);
        let unlock_start = arc.sample_drag(deg_point(165.0), 0.0, stay_start.locked_edge);
        assert_eq!(unlock_start.locked_edge, None);
        assert!((unlock_start.ratio - (30.0 / 270.0)).abs() < 1e-6);

        // Center dead-zone preserves prev_ratio and locked_edge.
        let dead = arc.sample_drag([124.0, 122.0], 0.62, None);
        assert!(dead.in_dead_zone);
        assert!((dead.ratio - 0.62).abs() < 1e-9);
        assert_eq!(dead.locked_edge, None);
    }

    #[test]
    fn grid_metrics_match_issue_269_section_06_13() {
        // 1140px with min_column_width=180, gap=12 -> 6 cols; 4 visible + 1 above + 1 below = 6 rows -> 36 slots.
        let wide = GridMetrics::compute(1140.0, 180.0, 12.0, 4, 1);
        assert_eq!(wide.columns, 6);
        assert!((wide.column_width - 180.0).abs() < 1e-4);
        assert_eq!(wide.materialized_rows, 6);
        assert_eq!(wide.materialized_slots, 36);
        assert_eq!(wide.visible_item_range(10, 1000), (54, 90));

        // 564px -> 3 cols -> 18 slots.
        let narrow = GridMetrics::compute(564.0, 180.0, 12.0, 4, 1);
        assert_eq!(narrow.columns, 3);
        assert!((narrow.column_width - 180.0).abs() < 1e-4);
        assert_eq!(narrow.materialized_rows, 6);
        assert_eq!(narrow.materialized_slots, 18);
        assert_eq!(narrow.visible_item_range(2, 100), (3, 21));

        // Prefetch rows clamped to WORKBENCH_MAX_PREFETCH_ROWS (4).
        let clamped = GridMetrics::compute(1140.0, 180.0, 12.0, 4, 99);
        assert_eq!(clamped.prefetch_rows, 4);
        assert_eq!(clamped.materialized_rows, 12);
    }

    #[test]
    fn circular_turntable_and_multipage_media_views_roundtrip_and_validate() {
        let turntable_raw = r##"{
            "kind": "canvas",
            "id": "dial",
            "size": [240.0, 240.0],
            "background": "#121316",
            "children": [
                {
                    "kind": "svg_decor",
                    "asset": "assets/platter.svg",
                    "center": [120.0, 120.0],
                    "size": [196.0, 196.0],
                    "rotate_clock": { "clock": "effective_playback_time", "period_secs": 1.8 }
                },
                {
                    "kind": "region",
                    "id": "tonearm",
                    "fallback": [
                        { "kind": "line", "x1": 120.0, "y1": 24.0, "x2": 120.0, "y2": 64.0, "width": 2.0, "color": "accent" }
                    ]
                },
                {
                    "kind": "range",
                    "id": "arc_seek",
                    "bind": "playback.position",
                    "action": "seek_absolute",
                    "step": 5.0,
                    "shape": {
                        "kind": "arc",
                        "center": [120.0, 120.0],
                        "radius": 96.0,
                        "start_deg": 135.0,
                        "sweep_deg": 270.0,
                        "width": 8.0
                    },
                    "hit_width": 24.0,
                    "track": "dim",
                    "fill": "accent",
                    "label": { "message_key": "seek.label" }
                },
                {
                    "kind": "button",
                    "id": "play_btn",
                    "action": "toggle_playback",
                    "shape": { "kind": "circle", "center": [120.0, 120.0], "radius": 28.0 },
                    "fill": "accent",
                    "foreground": "dark",
                    "icon": "play"
                },
                {
                    "kind": "button",
                    "id": "open_lyrics",
                    "action": "open_auxiliary",
                    "target": "lyrics",
                    "label": { "message_key": "lyrics.open" }
                },
                {
                    "kind": "text",
                    "bind": "media.title",
                    "format": "plain",
                    "center": [120.0, 186.0],
                    "foreground": "white",
                    "font_size": 12.0
                }
            ]
        }"##;
        let doc: WorkbenchViewDoc = assert_decode_exact(turntable_raw);
        let ctx = WorkbenchValidationContext {
            is_auxiliary: false,
            auxiliary_ids: BTreeSet::from(["lyrics".into()]),
            available_assets: Some(BTreeSet::from(["assets/platter.svg".into()])),
            default_locale_keys: Some(BTreeSet::from(["seek.label".into(), "lyrics.open".into()])),
        };
        let scope = doc.validate("assets/main.json", &ctx).expect("valid view");
        assert!(scope.bindings.contains(&ViewBinding::PlaybackPosition));
        assert!(scope.bindings.contains(&ViewBinding::MediaTitle));
        assert!(scope.actions.contains(&ViewAction::SeekAbsolute));
        assert!(scope.actions.contains(&ViewAction::TogglePlayback));
        assert!(scope.actions.contains(&ViewAction::OpenAuxiliary));
        assert_eq!(scope.auxiliary_targets, BTreeSet::from(["lyrics".into()]));
        assert_eq!(scope.region_ids, BTreeSet::from(["tonearm".into()]));
        assert!(!scope.has_viewport);

        // Multi-page media library with Grid + item.thumbnail + Viewport on player page.
        let library_raw = r#"{
            "kind": "pages",
            "start": "sources",
            "children": [
                {
                    "kind": "flow",
                    "id": "sources",
                    "direction": "column",
                    "gap": 8.0,
                    "children": [
                        {
                            "kind": "list",
                            "id": "source_list",
                            "bind": "media.sources",
                            "item": {
                                "kind": "button",
                                "id": "source_item",
                                "action": "browse_source",
                                "target": "entries",
                                "label": { "bind": "item.name" }
                            }
                        }
                    ]
                },
                {
                    "kind": "flow",
                    "id": "entries",
                    "direction": "column",
                    "compact_below": 640.0,
                    "children": [
                        {
                            "kind": "button",
                            "id": "back_btn",
                            "action": "navigate_back",
                            "label": { "value": "Back" }
                        },
                        {
                            "kind": "grid",
                            "id": "poster_grid",
                            "bind": "source.entries",
                            "min_column_width": 180.0,
                            "gap": 12.0,
                            "prefetch_rows": 1,
                            "item": {
                                "kind": "button",
                                "id": "entry_card",
                                "action": "play_entry",
                                "target": "player",
                                "label": { "bind": "item.name" },
                                "image": { "bind": "item.thumbnail", "aspect": [2, 3] }
                            }
                        }
                    ]
                },
                {
                    "kind": "flow",
                    "id": "player",
                    "direction": "column",
                    "children": [
                        { "kind": "viewport", "id": "main_video" },
                        { "kind": "slot", "id": "sub_slot", "accept": "subtitle_controls" }
                    ]
                }
            ]
        }"#;
        let lib_doc: WorkbenchViewDoc = assert_decode_exact(library_raw);
        let lib_scope = lib_doc
            .validate(
                "assets/library.json",
                &WorkbenchValidationContext::default(),
            )
            .expect("valid library view");
        assert!(lib_scope.has_viewport);
        assert!(lib_scope.bindings.contains(&ViewBinding::MediaSources));
        assert!(lib_scope.bindings.contains(&ViewBinding::SourceEntries));
        assert!(lib_scope.bindings.contains(&ViewBinding::ItemName));
        assert!(lib_scope.bindings.contains(&ViewBinding::ItemThumbnail));
        assert_eq!(
            lib_scope.slot_accepts,
            BTreeSet::from(["subtitle_controls".into()])
        );
    }

    #[test]
    fn validator_catches_all_contract_violations() {
        let base_ctx = WorkbenchValidationContext {
            is_auxiliary: false,
            auxiliary_ids: BTreeSet::from(["lyrics".into()]),
            available_assets: Some(BTreeSet::from(["assets/ok.svg".into()])),
            default_locale_keys: Some(BTreeSet::from(["ok.key".into()])),
        };

        // 1. Auxiliary views forbid Viewport and OpenAuxiliary.
        let aux_ctx = WorkbenchValidationContext {
            is_auxiliary: true,
            ..base_ctx.clone()
        };
        let aux_bad = ViewNode::Flow {
            id: None,
            direction: FlowDirection::Column,
            compact_below: None,
            gap: None,
            padding: None,
            background: None,
            children: vec![
                ViewNode::Viewport { id: "vp".into() },
                ViewNode::Button {
                    id: "open_sub".into(),
                    action: ViewAction::OpenAuxiliary,
                    target: Some("lyrics".into()),
                    label: None,
                    image: None,
                    shape: None,
                    fill: None,
                    foreground: None,
                    icon: None,
                },
            ],
        };
        let errs = validate_workbench_view("assets/aux.json", &aux_bad, &aux_ctx).unwrap_err();
        let codes: BTreeSet<_> = errs.iter().map(|d| d.code).collect();
        assert!(codes.contains("auxiliary_viewport_forbidden"));
        assert!(codes.contains("auxiliary_nested_open"));

        // 2. Duplicate simultaneous viewport, Button with SeekAbsolute, Range with wrong bind/action,
        // item.name outside template, unsafe/missing SVG, missing locale key, duplicate ID, unknown page target.
        let bad_tree = ViewNode::Pages {
            id: None,
            start: "missing_start".into(),
            children: vec![ViewNode::Flow {
                id: Some("p1".into()),
                direction: FlowDirection::Column,
                compact_below: None,
                gap: None,
                padding: None,
                background: None,
                children: vec![
                    ViewNode::Viewport { id: "vp1".into() },
                    ViewNode::Viewport { id: "vp2".into() },
                    ViewNode::Button {
                        id: "dup".into(),
                        action: ViewAction::SeekAbsolute,
                        target: None,
                        label: None,
                        image: None,
                        shape: None,
                        fill: None,
                        foreground: None,
                        icon: None,
                    },
                    ViewNode::Button {
                        id: "dup".into(),
                        action: ViewAction::NavigateTo,
                        target: Some("no_such_page".into()),
                        label: Some(TextSpec {
                            bind: Some(ViewBinding::ItemName),
                            value: None,
                            message_key: Some("missing.key".into()),
                        }),
                        image: Some(ImageBindSpec {
                            bind: ViewBinding::ItemThumbnail,
                            aspect: Some([0, 9]),
                        }),
                        shape: None,
                        fill: None,
                        foreground: None,
                        icon: None,
                    },
                    ViewNode::Range {
                        id: "bad_range".into(),
                        bind: ViewBinding::MediaTitle,
                        action: ViewAction::TogglePlayback,
                        step: 0.0,
                        shape: RangeShape::Arc {
                            center: [0.0, 0.0],
                            radius: -5.0,
                            start_deg: 0.0,
                            sweep_deg: 0.0,
                            width: 0.0,
                        },
                        hit_width: None,
                        track: None,
                        fill: None,
                        label: None,
                    },
                    ViewNode::SvgDecor {
                        id: None,
                        asset: "assets/missing.svg".into(),
                        center: None,
                        size: None,
                        tint: None,
                        rotate_clock: None,
                    },
                    ViewNode::SvgDecor {
                        id: None,
                        asset: "../escape.svg".into(),
                        center: None,
                        size: None,
                        tint: None,
                        rotate_clock: None,
                    },
                ],
            }],
        };
        let errs = validate_workbench_view("assets/bad.json", &bad_tree, &base_ctx).unwrap_err();
        let codes: BTreeSet<_> = errs.iter().map(|d| d.code).collect();
        for expected in [
            "unknown_pages_start",
            "duplicate_viewport",
            "button_seek_absolute",
            "duplicate_id",
            "unknown_page_target",
            "item_binding_outside_template",
            "missing_locale_key",
            "invalid_range_binding",
            "invalid_range_action",
            "invalid_geometry",
            "missing_svg_asset",
            "unsafe_svg_asset",
        ] {
            assert!(
                codes.contains(expected),
                "missing expected diagnostic `{expected}` in {codes:?}"
            );
        }

        // 3. Max depth (16) and max node count (512) bounds.
        let mut deep = ViewNode::Line {
            x1: 0.0,
            y1: 0.0,
            x2: 10.0,
            y2: 0.0,
            width: 1.0,
            color: Color::White,
        };
        for _ in 0..17 {
            deep = ViewNode::Flow {
                id: None,
                direction: FlowDirection::Column,
                compact_below: None,
                gap: None,
                padding: None,
                background: None,
                children: vec![deep],
            };
        }
        let deep_errs = validate_workbench_view("assets/deep.json", &deep, &base_ctx).unwrap_err();
        assert!(deep_errs.iter().any(|d| d.code == "max_depth"));

        let many = ViewNode::Flow {
            id: None,
            direction: FlowDirection::Column,
            compact_below: None,
            gap: None,
            padding: None,
            background: None,
            children: (0..520)
                .map(|_| ViewNode::Line {
                    x1: 0.0,
                    y1: 0.0,
                    x2: 1.0,
                    y2: 0.0,
                    width: 1.0,
                    color: Color::White,
                })
                .collect(),
        };
        let many_errs = validate_workbench_view("assets/many.json", &many, &base_ctx).unwrap_err();
        assert!(many_errs.iter().any(|d| d.code == "max_nodes"));
    }

    #[test]
    fn decor_nodes_validate_and_reject_interactive_or_unknown_fields() {
        let valid: Vec<DecorNode> = assert_decode_exact(
            r#"[
                {"kind":"line","x1":0.0,"y1":0.0,"x2":10.0,"y2":20.0,"width":2.0,"color":"accent"},
                {"kind":"arc","center":[50.0,50.0],"radius":30.0,"start_deg":0.0,"sweep_deg":180.0,"width":4.0,"color":"white"},
                {"kind":"circle","center":[50.0,50.0],"radius":6.0,"fill":"accent"},
                {"kind":"polyline","points":[[0.0,0.0],[10.0,10.0],[20.0,0.0]],"width":1.5,"color":"muted","closed":false}
            ]"#,
        );
        assert!(validate_decor_nodes(&valid).is_ok());

        // Interactive button or extra action fields are strictly rejected.
        assert!(
            serde_json::from_str::<DecorNode>(
                r#"{"kind":"button","id":"evil","action":"toggle_playback"}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<DecorNode>(
                r#"{"kind":"line","x1":0.0,"y1":0.0,"x2":1.0,"y2":1.0,"width":1.0,"color":"white","action":"toggle_playback"}"#
            )
            .is_err()
        );
    }

    #[test]
    fn decor_clock_ccw_arc_asset_paths_and_simultaneous_viewport_rules() {
        // DecorClock pure math.
        assert_eq!(DecorClock::Static.angle_deg(10.0, 0.5), 0.0);
        let spin = DecorClock::EffectivePlaybackTime { period_secs: 2.0 };
        assert!((spin.angle_deg(0.5, 0.0) - 90.0).abs() < 1e-4);
        assert!((spin.angle_deg(2.5, 0.0) - 90.0).abs() < 1e-4);
        let arm = DecorClock::MediaPosition {
            start_deg: -15.0,
            end_deg: 25.0,
        };
        assert!((arm.angle_deg(0.0, 0.0) - (-15.0)).abs() < 1e-4);
        assert!((arm.angle_deg(0.0, 0.5) - 5.0).abs() < 1e-4);
        assert!((arm.angle_deg(0.0, 1.5) - 25.0).abs() < 1e-4);

        // Counter-clockwise arc and full-circle arc.
        let ccw = ArcSpec {
            center: [100.0, 100.0],
            radius: 50.0,
            start_deg: 45.0,
            sweep_deg: -270.0,
            width: 6.0,
        };
        assert!(ccw.hit_test([100.0, 50.0], 16.0)); // top = 270 deg -> ccw delta = 135 deg -> 0.5
        let mid = ccw.sample_drag([100.0, 50.0], 0.0, None);
        assert!((mid.ratio - 0.5).abs() < 1e-6);
        assert!(!ccw.hit_test([100.0, 150.0], 16.0)); // bottom gap

        let full = ArcSpec {
            center: [100.0, 100.0],
            radius: 50.0,
            start_deg: 0.0,
            sweep_deg: 360.0,
            width: 6.0,
        };
        assert!(full.hit_test([100.0, 150.0], 16.0));
        let q = full.sample_drag([100.0, 150.0], 0.0, None);
        assert!((q.ratio - 0.25).abs() < 1e-6);

        // Asset path edge cases.
        assert!(is_safe_asset_path("assets/views/main.v1.json", ".json"));
        for bad in [
            "assets/CON.svg",
            "assets/sub/NUL.json",
            "assets/a..svg",
            "assets/.svg",
            "/assets/ok.svg",
            "assets//ok.svg",
            "assets/ok.SVG",
            "https://example.com/a.svg",
        ] {
            assert!(
                !is_safe_asset_path(bad, ".svg"),
                "expected rejection for {bad}"
            );
        }

        // Pages allowing 1 viewport per mutually exclusive page passes; outer + inner fails;
        // interactive button inside Region.fallback fails.
        let ctx = WorkbenchValidationContext::default();
        let exclusive_pages = ViewNode::Pages {
            id: None,
            start: "a".into(),
            children: vec![
                ViewNode::Flow {
                    id: Some("a".into()),
                    direction: FlowDirection::Column,
                    compact_below: None,
                    gap: None,
                    padding: None,
                    background: None,
                    children: vec![ViewNode::Viewport { id: "vp_a".into() }],
                },
                ViewNode::Flow {
                    id: Some("b".into()),
                    direction: FlowDirection::Column,
                    compact_below: None,
                    gap: None,
                    padding: None,
                    background: None,
                    children: vec![ViewNode::Viewport { id: "vp_b".into() }],
                },
            ],
        };
        assert!(validate_workbench_view("assets/ok.json", &exclusive_pages, &ctx).is_ok());

        let outer_plus_inner = ViewNode::Flow {
            id: None,
            direction: FlowDirection::Column,
            compact_below: None,
            gap: None,
            padding: None,
            background: None,
            children: vec![
                ViewNode::Viewport {
                    id: "vp_outer".into(),
                },
                exclusive_pages,
                ViewNode::Region {
                    id: "r1".into(),
                    fallback: vec![ViewNode::Button {
                        id: "bad_btn".into(),
                        action: ViewAction::TogglePlayback,
                        target: None,
                        label: None,
                        image: None,
                        shape: None,
                        fill: None,
                        foreground: None,
                        icon: None,
                    }],
                },
            ],
        };
        let errs =
            validate_workbench_view("assets/bad2.json", &outer_plus_inner, &ctx).unwrap_err();
        let codes: BTreeSet<_> = errs.iter().map(|d| d.code).collect();
        assert!(codes.contains("duplicate_viewport"));
        assert!(codes.contains("interactive_in_region"));
    }

    #[test]
    fn validator_forbids_slot_in_auxiliary_and_recursive_region_or_template_nesting() {
        let base_ctx = WorkbenchValidationContext::default();
        let aux_ctx = WorkbenchValidationContext {
            is_auxiliary: true,
            ..WorkbenchValidationContext::default()
        };

        // [UI-1] Component-slot / auxiliary views cannot declare `ViewNode::Slot` (blocks cycles).
        let aux_slot = ViewNode::Flow {
            id: None,
            direction: FlowDirection::Column,
            compact_below: None,
            gap: None,
            padding: None,
            background: None,
            children: vec![ViewNode::Slot {
                id: "nested_slot".into(),
                accept: "media.tools".into(),
            }],
        };
        let errs = validate_workbench_view("assets/slot.json", &aux_slot, &aux_ctx).unwrap_err();
        assert!(errs.iter().any(|d| d.code == "auxiliary_slot_forbidden"));

        // [UI-8a] `Region.fallback` forbids nested `Region`, `Canvas`, `Flow`, and `Pages`.
        let bad_region_fallback = ViewNode::Region {
            id: "outer_region".into(),
            fallback: vec![
                ViewNode::Region {
                    id: "inner_region".into(),
                    fallback: Vec::new(),
                },
                ViewNode::Canvas {
                    id: None,
                    size: [100.0, 100.0],
                    background: None,
                    children: Vec::new(),
                },
                ViewNode::Flow {
                    id: None,
                    direction: FlowDirection::Row,
                    compact_below: None,
                    gap: None,
                    padding: None,
                    background: None,
                    children: Vec::new(),
                },
                ViewNode::Pages {
                    id: None,
                    start: "p1".into(),
                    children: vec![ViewNode::Text {
                        id: Some("p1".into()),
                        bind: None,
                        value: Some("hi".into()),
                        message_key: None,
                        format: None,
                        center: None,
                        foreground: None,
                        font_size: None,
                    }],
                },
            ],
        };
        let fb_errs =
            validate_workbench_view("assets/fb.json", &bad_region_fallback, &base_ctx).unwrap_err();
        let fb_codes: BTreeSet<_> = fb_errs.iter().map(|d| d.code).collect();
        assert!(fb_codes.contains("nested_region_forbidden"));
        assert!(fb_codes.contains("container_in_region"));

        // Leaf decorative nodes inside `Region.fallback` remain valid.
        let ok_region_fallback = ViewNode::Region {
            id: "ok_region".into(),
            fallback: vec![
                ViewNode::Line {
                    x1: 0.0,
                    y1: 0.0,
                    x2: 10.0,
                    y2: 10.0,
                    width: 2.0,
                    color: Color::Accent,
                },
                ViewNode::Text {
                    id: None,
                    bind: None,
                    value: Some("Fallback".into()),
                    message_key: None,
                    format: None,
                    center: None,
                    foreground: None,
                    font_size: None,
                },
            ],
        };
        assert!(
            validate_workbench_view("assets/ok_fb.json", &ok_region_fallback, &base_ctx).is_ok()
        );

        // [UI-8b] Repeating `list.item` / `grid.item` forbids `List`, `Grid`, `Pages`, and `Slot`.
        let leaf_btn = |id: &str| ViewNode::Button {
            id: id.into(),
            action: ViewAction::PlayEntry,
            target: None,
            label: Some(TextSpec {
                bind: Some(ViewBinding::ItemName),
                value: None,
                message_key: None,
            }),
            image: None,
            shape: None,
            fill: None,
            foreground: None,
            icon: None,
        };
        let nested_in_item = ViewNode::List {
            id: "outer_list".into(),
            bind: ViewBinding::MediaSources,
            item: Box::new(ViewNode::Flow {
                id: None,
                direction: FlowDirection::Column,
                compact_below: None,
                gap: None,
                padding: None,
                background: None,
                children: vec![
                    ViewNode::List {
                        id: "inner_list".into(),
                        bind: ViewBinding::SourceEntries,
                        item: Box::new(leaf_btn("b1")),
                    },
                    ViewNode::Grid {
                        id: "inner_grid".into(),
                        bind: ViewBinding::SourceEntries,
                        min_column_width: 120.0,
                        gap: 8.0,
                        prefetch_rows: None,
                        item: Box::new(leaf_btn("b2")),
                    },
                    ViewNode::Pages {
                        id: None,
                        start: "p1".into(),
                        children: vec![ViewNode::Text {
                            id: Some("p1".into()),
                            bind: None,
                            value: Some("page".into()),
                            message_key: None,
                            format: None,
                            center: None,
                            foreground: None,
                            font_size: None,
                        }],
                    },
                    ViewNode::Slot {
                        id: "item_slot".into(),
                        accept: "media.tools".into(),
                    },
                ],
            }),
        };
        let item_errs =
            validate_workbench_view("assets/item.json", &nested_in_item, &base_ctx).unwrap_err();
        let item_codes: BTreeSet<_> = item_errs.iter().map(|d| d.code).collect();
        assert!(item_codes.contains("collection_in_template"));
        assert!(item_codes.contains("pages_in_template"));
        assert!(item_codes.contains("slot_in_template"));

        // Non-nested `Flow` item template inside `List` remains valid.
        let ok_item = ViewNode::List {
            id: "ok_list".into(),
            bind: ViewBinding::SourceEntries,
            item: Box::new(ViewNode::Flow {
                id: None,
                direction: FlowDirection::Row,
                compact_below: None,
                gap: Some(6.0),
                padding: None,
                background: None,
                children: vec![leaf_btn("ok_btn")],
            }),
        };
        assert!(validate_workbench_view("assets/ok_item.json", &ok_item, &base_ctx).is_ok());
    }
}
