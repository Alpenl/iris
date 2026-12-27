//! Declarative workbench view node schema, bindings, actions, and decorative primitives.

use serde::{Deserialize, Serialize};

use crate::{Color, LayoutDirection};

use super::{
    ArcSpec, DerivedWorkbenchScope, MAX_CANVAS_EXTENT, MAX_STROKE_WIDTH, WORKBENCH_MAX_DECOR_NODES,
    WORKBENCH_MAX_POLYLINE_POINTS, WorkbenchDiagnostic, WorkbenchValidationContext, valid_color,
    valid_point, valid_pos_finite, valid_unit_finite, validate_workbench_view,
};

/// Flow container main axis direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowDirection {
    Row,
    #[default]
    Column,
}

/// Logical alignment along a container's inline axis (mirrored automatically in RTL).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowAlign {
    #[default]
    Start,
    Center,
    End,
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
    #[serde(rename = "playback.duration")]
    PlaybackDuration,
    #[serde(rename = "playback.paused")]
    PlaybackPaused,
    #[serde(rename = "playback.buffering")]
    PlaybackBuffering,
    #[serde(rename = "playback.seekable")]
    PlaybackSeekable,
    #[serde(rename = "playback.volume")]
    PlaybackVolume,
    #[serde(rename = "playback.muted")]
    PlaybackMuted,
    #[serde(rename = "playback.mode")]
    PlaybackMode,
    #[serde(rename = "audio.codec")]
    AudioCodec,
    #[serde(rename = "audio.sample_rate")]
    AudioSampleRate,
    #[serde(rename = "audio.channels")]
    AudioChannels,
    #[serde(rename = "audio.bit_depth")]
    AudioBitDepth,
    #[serde(rename = "audio.bitrate")]
    AudioBitrate,
    #[serde(rename = "audio.format")]
    AudioFormat,
    #[serde(rename = "audio.levels")]
    AudioLevels,
    #[serde(rename = "audio.spectrum")]
    AudioSpectrum,
    #[serde(rename = "playback.timed_text")]
    TimedText,

    #[serde(rename = "playback.variant")]
    PlaybackVariant,
    #[serde(rename = "playback.list")]
    PlaybackList,
    #[serde(rename = "media.creator")]
    MediaCreator,
    #[serde(rename = "media.collection")]
    MediaCollection,
    #[serde(rename = "media.cover")]
    MediaCover,
    #[serde(rename = "item.creator")]
    ItemCreator,
    #[serde(rename = "item.collection")]
    ItemCollection,
    #[serde(rename = "item.unavailable_reason")]
    ItemUnavailableReason,
    #[serde(rename = "playback.group_progress")]
    GroupProgress,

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
    #[serde(rename = "selection.thumbnail")]
    SelectionThumbnail,
    #[serde(rename = "selection.description")]
    SelectionDescription,
    #[serde(rename = "selection.badge")]
    SelectionBadge,
    #[serde(rename = "selection.subtitle")]
    SelectionSubtitle,
    #[serde(rename = "item.description")]
    ItemDescription,
    #[serde(rename = "item.badge")]
    ItemBadge,
    #[serde(rename = "item.subtitle")]
    ItemSubtitle,
}

impl ViewBinding {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PlaybackPosition => "playback.position",
            Self::PlaybackDuration => "playback.duration",
            Self::PlaybackPaused => "playback.paused",
            Self::PlaybackBuffering => "playback.buffering",
            Self::PlaybackSeekable => "playback.seekable",
            Self::PlaybackVolume => "playback.volume",
            Self::PlaybackMuted => "playback.muted",
            Self::PlaybackVariant => "playback.variant",
            Self::PlaybackList => "playback.list",
            Self::MediaCreator => "media.creator",
            Self::MediaCollection => "media.collection",
            Self::MediaCover => "media.cover",
            Self::ItemCreator => "item.creator",
            Self::ItemCollection => "item.collection",
            Self::ItemUnavailableReason => "item.unavailable_reason",
            Self::GroupProgress => "playback.group_progress",
            Self::AudioCodec => "audio.codec",
            Self::AudioSampleRate => "audio.sample_rate",
            Self::AudioChannels => "audio.channels",
            Self::AudioBitDepth => "audio.bit_depth",
            Self::AudioBitrate => "audio.bitrate",
            Self::AudioFormat => "audio.format",
            Self::AudioLevels => "audio.levels",
            Self::AudioSpectrum => "audio.spectrum",
            Self::TimedText => "playback.timed_text",
            Self::PlaybackMode => "playback.mode",
            Self::MediaTitle => "media.title",
            Self::LyricsCurrentLine => "lyrics.current_line",
            Self::MediaSources => "media.sources",
            Self::SourceEntries => "source.entries",
            Self::SelectionName => "selection.name",
            Self::ItemName => "item.name",
            Self::ItemThumbnail => "item.thumbnail",
            Self::SelectionThumbnail => "selection.thumbnail",
            Self::SelectionDescription => "selection.description",
            Self::SelectionBadge => "selection.badge",
            Self::SelectionSubtitle => "selection.subtitle",
            Self::ItemDescription => "item.description",
            Self::ItemBadge => "item.badge",
            Self::ItemSubtitle => "item.subtitle",
        }
    }

    pub const fn is_item_scoped(self) -> bool {
        matches!(
            self,
            Self::ItemName
                | Self::ItemSubtitle
                | Self::ItemBadge
                | Self::ItemDescription
                | Self::ItemThumbnail
                | Self::ItemCreator
                | Self::ItemCollection
                | Self::ItemUnavailableReason
        )
    }

    pub const fn is_collection(self) -> bool {
        matches!(self, Self::MediaSources | Self::SourceEntries)
    }

    pub const fn is_image(self) -> bool {
        matches!(self, Self::ItemThumbnail | Self::SelectionThumbnail)
    }
}

/// Fixed host-owned direct user actions triggered by declarative workbench controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewAction {
    InvokeComponentCommand,
    SeekAbsolute,
    TogglePlayback,
    OpenPrevious,
    OpenNext,
    ToggleMute,
    CyclePlaybackMode,
    SetVolume,
    ChooseVariant,
    ChoosePlaybackMode,
    PlayGroup,
    PlayFromBeginning,
    ResumeEntry,
    QueueNext,
    ReplaceQueue,
    RetryStream,
    CancelGroup,

    ToggleFullscreen,
    OpenAuxiliary,
    BrowseSource,
    OpenEntry,
    PlayEntry,
    RunEntryAction,
    EntryActions,
    ChooseSubtitle,
    TranslateTrack,
    NavigateBack,
    NavigateTo,
}

impl ViewAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvokeComponentCommand => "invoke_component_command",
            Self::SeekAbsolute => "seek_absolute",
            Self::TogglePlayback => "toggle_playback",
            Self::OpenPrevious => "open_previous",
            Self::OpenNext => "open_next",
            Self::ToggleMute => "toggle_mute",
            Self::CyclePlaybackMode => "cycle_playback_mode",
            Self::ChooseVariant => "choose_variant",
            Self::ChoosePlaybackMode => "choose_playback_mode",
            Self::PlayGroup => "play_group",
            Self::PlayFromBeginning => "play_from_beginning",
            Self::ResumeEntry => "resume_entry",
            Self::QueueNext => "queue_next",
            Self::ReplaceQueue => "replace_queue",
            Self::RetryStream => "retry_stream",
            Self::CancelGroup => "cancel_group",
            Self::SetVolume => "set_volume",
            Self::ToggleFullscreen => "toggle_fullscreen",
            Self::OpenAuxiliary => "open_auxiliary",
            Self::BrowseSource => "browse_source",
            Self::OpenEntry => "open_entry",
            Self::PlayEntry => "play_entry",
            Self::RunEntryAction => "run_entry_action",
            Self::EntryActions => "entry_actions",
            Self::ChooseSubtitle => "choose_subtitle",
            Self::TranslateTrack => "translate_track",
            Self::NavigateBack => "navigate_back",
            Self::NavigateTo => "navigate_to",
        }
    }

    pub const fn is_page_navigation(self) -> bool {
        matches!(
            self,
            Self::BrowseSource
                | Self::OpenEntry
                | Self::PlayEntry
                | Self::PlayGroup
                | Self::PlayFromBeginning
                | Self::ResumeEntry
                | Self::NavigateTo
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

    /// Validate a packaged view against the minimum API declared in its own manifest.
    /// Overall host compatibility is checked separately when loading the manifest.
    pub fn validate_for_api(
        &self,
        file: &str,
        ctx: &WorkbenchValidationContext,
        api_version: Option<&str>,
    ) -> Result<DerivedWorkbenchScope, Vec<WorkbenchDiagnostic>> {
        use crate::{PLAYBACK_API, WORKBENCH_EXT_API};
        let scope = self.validate(file, ctx)?;
        let parsed = api_version.and_then(crate::ApiVersion::parse);
        if scope.uses_catalog && parsed.is_none_or(|v| !v.supports(crate::CATALOG_API)) {
            return Err(vec![WorkbenchDiagnostic {
                file: file.into(),
                path: "root".into(),
                code: "catalog_api_version",
                message: "catalog controls require API 0.1.8".into(),
            }]);
        }
        if scope.requires_extended_playback() && parsed.is_none_or(|v| !v.supports(PLAYBACK_API)) {
            return Err(vec![WorkbenchDiagnostic {
                file: file.to_owned(),
                path: "root".into(),
                code: "playback_api_version",
                message: format!(
                    "extended playback bindings and actions require api_version >= {PLAYBACK_API}"
                ),
            }]);
        }
        if scope.uses_workbench_ext && parsed.is_none_or(|v| !v.supports(WORKBENCH_EXT_API)) {
            return Err(vec![WorkbenchDiagnostic {
                file: file.to_owned(),
                path: "root".into(),
                code: "workbench_ext_api_version",
                message: format!(
                    "RTL layout direction, logical alignment, and directional padding require api_version >= {WORKBENCH_EXT_API}"
                ),
            }]);
        }
        Ok(scope)
    }
}

impl From<ViewNode> for WorkbenchViewDoc {
    fn from(root: ViewNode) -> Self {
        Self { root }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogSource {
    pub source_id: String,
    pub folder_id: Option<String>,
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
        layout_direction: Option<LayoutDirection>,
        #[serde(default)]
        align: Option<FlowAlign>,
        #[serde(default)]
        compact_below: Option<f32>,
        #[serde(default)]
        gap: Option<f32>,
        #[serde(default)]
        padding: Option<f32>,
        #[serde(default)]
        padding_start: Option<f32>,
        #[serde(default)]
        padding_end: Option<f32>,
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
    SearchField {
        id: String,
        placeholder: String,
        target: String,
        source: Option<CatalogSource>,
    },
    SourceFilters {
        id: String,
    },
    NumberGrid {
        id: String,
        bind: ViewBinding,
        target: Option<String>,
    },
    SiblingPicker {
        id: String,
    },
    List {
        id: String,
        source: Option<CatalogSource>,
        title: Option<String>,
        bind: ViewBinding,
        item: Box<ViewNode>,
    },
    Grid {
        id: String,
        source: Option<CatalogSource>,
        title: Option<String>,
        max_rows: Option<u8>,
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
    ComponentValue {
        id: String,
        field: String,
        format: ComponentFormat,
    },
    ComponentSwitch {
        id: String,
        field: String,
        target: String,
        presentation: ComponentPresentation,
        label: TextSpec,
    },
    Button {
        id: String,
        folder_target: Option<String>,
        source: Option<CatalogSource>,
        subtitle: Option<Box<TextSpec>>,
        badge: Option<Box<TextSpec>>,
        #[serde(default)]
        show_progress: bool,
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
    /// Host-owned media surfaces. Analysis requires separate permission in the active window.
    TimedText {
        id: String,
    },
    AudioLevels {
        id: String,
    },
    AudioSpectrum {
        id: String,
    },
    /// A virtual projection of the native playlist. The provider cannot enumerate it.
    PlaybackList {
        id: String,
    },
    /// A host-rendered image with a bounded logical size.
    MediaCover {
        id: String,
        size: u16,
    },
    Viewport {
        id: String,
    },
    /// User-selected provider, rendered and dispatched entirely by the host.
    ContentPanel {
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
            Self::SearchField { id, .. }
            | Self::SourceFilters { id }
            | Self::NumberGrid { id, .. }
            | Self::SiblingPicker { id }
            | Self::List { id, .. }
            | Self::Grid { id, .. }
            | Self::Range { id, .. }
            | Self::ComponentValue { id, .. }
            | Self::ComponentSwitch { id, .. }
            | Self::Button { id, .. }
            | Self::PlaybackList { id }
            | Self::MediaCover { id, .. }
            | Self::TimedText { id }
            | Self::AudioLevels { id }
            | Self::AudioSpectrum { id }
            | Self::Viewport { id }
            | Self::ContentPanel { id }
            | Self::Slot { id, .. }
            | Self::Region { id, .. } => Some(id.as_str()),
            Self::Line { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentFormat {
    DurationMs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentPresentation {
    Overlay,
}
