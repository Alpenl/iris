use crate::actor::Update;
use crate::hub::Binding;
use iris_api::{
    Color, DecorNode, OverlayNode, PluginModal, PresetSpec, SidebarPanel, StatusBadge,
    ToolbarButton, UiThemeSpec,
    v2::{Capability, HostCommand},
};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const MIN_OVERRIDE_UPDATE_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DirtySlots {
    pub sidebar: bool,
    pub status: bool,
    pub toolbar: bool,
    pub overlay: bool,
    pub theme: bool,
    pub preset: bool,
    pub modal: bool,
    pub sources: bool,
    pub workbench_region: bool,
    pub component: bool,
    pub panels: bool,
}
impl DirtySlots {
    pub const fn all() -> Self {
        Self {
            sidebar: true,
            status: true,
            toolbar: true,
            overlay: true,
            theme: true,
            preset: true,
            modal: true,
            sources: true,
            workbench_region: true,
            component: true,
            panels: true,
        }
    }
    pub fn merge(&mut self, o: Self) {
        self.sidebar |= o.sidebar;
        self.status |= o.status;
        self.toolbar |= o.toolbar;
        self.overlay |= o.overlay;
        self.theme |= o.theme;
        self.preset |= o.preset;
        self.modal |= o.modal;
        self.sources |= o.sources;
        self.workbench_region |= o.workbench_region;
        self.component |= o.component;
        self.panels |= o.panels;
    }
    pub const fn should_notify_ui(self, fullscreen: bool, chrome: bool, sidebar: bool) -> bool {
        if self.panels {
            return true;
        }
        if fullscreen && !chrome && !sidebar {
            self.overlay || self.modal || self.theme || self.workbench_region || self.component
        } else {
            self.overlay
                || self.modal
                || self.theme
                || self.preset
                || self.sources
                || self.status
                || self.toolbar
                || self.workbench_region
                || self.component
                || (self.sidebar && sidebar)
        }
    }
}
// A durable UI slot must not pin unrelated, one-shot attachment handles.
struct Slot {
    command: Box<HostCommand>,
    generation: iris_api::v2::Generation,
}
impl Slot {
    fn command(&self) -> &HostCommand {
        &self.command
    }
}
enum SlotState {
    Manifest,
    Runtime(Slot),
    Cleared,
}
struct OverrideSlot<T> {
    state: SlotState,
    last_update: Option<Instant>,
    _marker: std::marker::PhantomData<fn() -> T>,
}
impl<T: PartialEq> OverrideSlot<T> {
    fn new() -> Self {
        Self {
            state: SlotState::Manifest,
            last_update: None,
            _marker: std::marker::PhantomData,
        }
    }

    fn resolve<'a>(
        &'a self,
        manifest: Option<&'a T>,
        runtime: impl FnOnce(&'a HostCommand) -> Option<&'a T>,
    ) -> Option<&'a T> {
        match &self.state {
            SlotState::Manifest => manifest,
            SlotState::Runtime(slot) => runtime(slot.command()),
            SlotState::Cleared => None,
        }
    }

    fn apply_update(
        &mut self,
        changed: bool,
        has_value: bool,
        make_slot: impl FnOnce() -> Slot,
        label: &str,
        plugin_id: &str,
        mark_dirty: impl FnOnce(),
    ) {
        if changed {
            let now = Instant::now();
            if self
                .last_update
                .is_some_and(|prev| now.duration_since(prev) < MIN_OVERRIDE_UPDATE_INTERVAL)
            {
                log::warn!("rate-limiting rapid {label} updates from plugin {plugin_id}");
                return;
            }
            self.last_update = Some(now);
            mark_dirty();
        }
        self.state = if has_value {
            SlotState::Runtime(make_slot())
        } else {
            SlotState::Cleared
        };
    }
}
pub(super) struct Slots {
    pub binding: Arc<Binding>,
    pub(super) content_owner: Option<u64>,
    sidebar: Option<Slot>,
    /// Keyed by dock panel mount. `None` is the sidebar.
    pub(super) collections: BTreeMap<Option<iris_api::v2::Id>, Box<super::collections::Mount>>,
    status: Option<Slot>,
    toolbar: Option<Slot>,
    overlay: Option<Slot>,
    modal: Option<Slot>,
    theme: OverrideSlot<UiThemeSpec>,
    preset: OverrideSlot<PresetSpec>,
    workbench_regions: BTreeMap<String, Vec<DecorNode>>,
    pub modal_order: u64,
}
impl Slots {
    pub(crate) fn new(binding: Arc<Binding>) -> Self {
        Self {
            binding,
            content_owner: crate::instance::next_id().ok(),
            sidebar: None,
            collections: BTreeMap::new(),
            status: None,
            toolbar: None,
            overlay: None,
            modal: None,
            theme: OverrideSlot::new(),
            preset: OverrideSlot::new(),
            workbench_regions: BTreeMap::new(),
            modal_order: 0,
        }
    }
    pub(crate) fn workbench_region(&self, region_id: &str) -> &[DecorNode] {
        self.workbench_regions
            .get(region_id)
            .map_or(&[], Vec::as_slice)
    }
    pub(crate) fn remove_workbench_region(&mut self, region_id: &str) {
        self.workbench_regions.remove(region_id);
    }
    pub(crate) fn clear_workbench_regions(&mut self) -> bool {
        let had = !self.workbench_regions.is_empty();
        self.workbench_regions.clear();
        had
    }
    pub(super) fn sidebar_generation(&self) -> Option<iris_api::v2::Generation> {
        self.sidebar.as_ref().map(|slot| slot.generation)
    }
    pub(crate) fn sidebar(&self) -> Option<&SidebarPanel> {
        match self.sidebar.as_ref()?.command() {
            HostCommand::SetSidebar { panel } => panel.as_deref(),
            _ => None,
        }
    }
    pub(crate) fn statuses(&self) -> &[StatusBadge] {
        match self.status.as_ref().map(Slot::command) {
            Some(HostCommand::SetStatuses { badges }) => badges,
            _ => &[],
        }
    }
    pub(crate) fn toolbar(&self) -> &[ToolbarButton] {
        match self.toolbar.as_ref().map(Slot::command) {
            Some(HostCommand::SetToolbar { buttons }) => buttons,
            _ => &[],
        }
    }
    pub(crate) fn overlay(&self) -> &[OverlayNode] {
        match self.overlay.as_ref().map(Slot::command) {
            Some(HostCommand::SetOverlay { nodes }) => nodes,
            _ => &[],
        }
    }
    pub(crate) fn clear_component(&mut self) {
        self.collections.remove(&None);
        self.sidebar = None;
        self.status = None;
        self.overlay = None;
    }
    pub(crate) fn clear_overlay(&mut self) -> bool {
        self.overlay.take().is_some()
    }
    pub(crate) fn has_opaque_cover(&self) -> bool {
        has_opaque_cover_nodes(self.overlay())
    }
    pub(crate) fn modal(&self) -> Option<&PluginModal> {
        match self.modal.as_ref()?.command() {
            HostCommand::OpenModal { modal } => Some(modal),
            _ => None,
        }
    }
    pub(crate) fn theme(&self) -> Option<&UiThemeSpec> {
        if !self.binding.installed.grants.contains(&Capability::UiTheme) {
            return None;
        }
        self.theme
            .resolve(self.binding.manifest.theme.as_ref(), |cmd| match cmd {
                HostCommand::SetTheme { theme } => theme.as_deref(),
                _ => None,
            })
    }
    pub(crate) fn preset(&self) -> Option<&PresetSpec> {
        self.preset
            .resolve(self.binding.manifest.preset.as_ref(), |cmd| match cmd {
                HostCommand::SetPreset { preset } => preset.as_deref(),
                _ => None,
            })
    }
    pub(crate) fn dismiss_modal(&mut self) {
        self.modal = None;
    }
    /// Returns `true` when this plugin currently retains live UI presentation state
    /// (open modal, sidebar, status badges, toolbar buttons, viewport overlay, dynamic
    /// runtime theme/preset override, or populated workbench regions) that requires the
    /// plugin binding to stay live across standby windows.
    pub(crate) fn has_active_content(&self) -> bool {
        self.sidebar.is_some()
            || self.status.is_some()
            || self.toolbar.is_some()
            || self.overlay.is_some()
            || self.modal.is_some()
            || matches!(self.theme.state, SlotState::Runtime(_))
            || matches!(self.preset.state, SlotState::Runtime(_))
            || !self.workbench_regions.is_empty()
    }
    pub(crate) fn apply(
        &mut self,
        update: &Arc<Update>,
        index: usize,
        order: u64,
        is_selected_theme: bool,
        dirty: &mut DirtySlots,
        region_allowed: impl FnOnce(&str, iris_api::v2::Id) -> bool,
    ) -> bool {
        let slot = || Slot {
            command: Box::new(update.commands[index].clone()),
            generation: update.generation,
        };
        match &update.commands[index] {
            HostCommand::OpenDockPanel { .. }
            | HostCommand::SetDockPanel { .. }
            | HostCommand::CloseDockPanel { .. }
            | HostCommand::WriteTextArea { .. }
            | HostCommand::ResolveTextAreaSubmit { .. }
            | HostCommand::CollectionBatch { .. }
            | HostCommand::CollectionChanged { .. }
            | HostCommand::CollectionError { .. }
            | HostCommand::ContentResult { .. }
            | HostCommand::ComponentResult { .. }
            | HostCommand::ComponentState { .. } => {
                return false;
            }
            HostCommand::SetSidebar { panel } => {
                if self.adopt_sidebar(panel.as_deref(), update.generation) {
                    dirty.sidebar = true;
                    self.sidebar = panel.as_ref().map(|_| slot());
                }
            }
            HostCommand::SetStatuses { badges } => {
                if self.statuses() != badges.as_slice() {
                    dirty.status = true;
                    self.status = (!badges.is_empty()).then(slot);
                }
            }
            HostCommand::SetToolbar { buttons } => {
                if self.toolbar() != buttons {
                    dirty.toolbar = true;
                    self.toolbar = (!buttons.is_empty()).then(slot);
                }
            }
            HostCommand::SetOverlay { nodes } => {
                if self.overlay() != nodes {
                    dirty.overlay = true;
                    self.overlay = (!nodes.is_empty()).then(slot);
                }
            }
            HostCommand::OpenModal { modal } => {
                if self.modal() != Some(modal) {
                    dirty.modal = true;
                    self.modal = Some(slot());
                    self.modal_order = order;
                }
            }
            HostCommand::CloseModal { id } => {
                if self
                    .modal()
                    .is_some_and(|modal| id.as_ref().is_none_or(|id| *id == modal.id))
                {
                    dirty.modal = true;
                    self.modal = None;
                }
            }
            HostCommand::SetTheme { theme } => {
                if let Some(spec) = theme.as_deref() {
                    let ext_used = !spec.fonts.is_empty() || spec.direction.is_some();
                    if ext_used && !self.binding.manifest.supports_workbench_ext() {
                        return false;
                    }
                    if !spec.fonts.is_empty() {
                        let declared = self.binding.manifest.theme.as_ref().map(|t| &t.fonts);
                        let all_verified = declared.is_some_and(|manifest_fonts| {
                            spec.fonts
                                .values()
                                .all(|path| manifest_fonts.values().any(|mp| mp == path))
                        });
                        if !all_verified {
                            return false;
                        }
                    }
                }
                let changed = self.theme() != theme.as_deref();
                let plugin_id = &self.binding.manifest.id;
                self.theme.apply_update(
                    changed,
                    theme.is_some(),
                    slot,
                    "SetTheme",
                    plugin_id,
                    || {
                        if is_selected_theme {
                            dirty.theme = true;
                        }
                    },
                );
            }
            HostCommand::SetPreset { preset } => {
                let changed = self.preset() != preset.as_deref();
                let plugin_id = &self.binding.manifest.id;
                self.preset.apply_update(
                    changed,
                    preset.is_some(),
                    slot,
                    "SetPreset",
                    plugin_id,
                    || dirty.preset = true,
                );
            }
            HostCommand::SetWorkbenchRegion {
                region_id,
                generation,
                nodes,
            } => {
                let declared = self
                    .binding
                    .workbench
                    .as_ref()
                    .is_some_and(|b| b.has_region(region_id));
                if declared
                    && generation.media == update.generation.media
                    && region_allowed(region_id, generation.media)
                    && iris_api::validate_decor_nodes(nodes).is_ok()
                {
                    let changed = self.workbench_region(region_id) != nodes.as_slice();
                    if changed {
                        dirty.workbench_region = true;
                        if nodes.is_empty() {
                            self.workbench_regions.remove(region_id);
                        } else {
                            self.workbench_regions
                                .insert(region_id.clone(), nodes.clone());
                        }
                    }
                }
            }
            // Not a UI slot: `effects::classify_command` routes it, or the runtime / hub
            // consumed it upstream. Listed explicitly so a new command must pick a route.
            HostCommand::TogglePlayback
            | HostCommand::SetPaused { .. }
            | HostCommand::StopPlayback
            | HostCommand::SeekRelative { .. }
            | HostCommand::SeekAbsolute { .. }
            | HostCommand::SeekPercent { .. }
            | HostCommand::FrameStep
            | HostCommand::FrameBackStep
            | HostCommand::NextChapter
            | HostCommand::PrevChapter
            | HostCommand::SelectChapter { .. }
            | HostCommand::SubSeekPrev
            | HostCommand::SubSeekNext
            | HostCommand::ApplyAutoRule { .. }
            | HostCommand::SetSpeed { .. }
            | HostCommand::SetVolume { .. }
            | HostCommand::ToggleMute
            | HostCommand::OpenNext
            | HostCommand::OpenPrevious
            | HostCommand::ToggleFavorite
            | HostCommand::SetAbLoop { .. }
            | HostCommand::ClearAbLoop
            | HostCommand::SelectSubtitleTrack { .. }
            | HostCommand::SelectSecondarySubtitleTrack { .. }
            | HostCommand::SelectAudioTrack { .. }
            | HostCommand::ToggleSubtitles
            | HostCommand::ToggleSecondarySubtitles
            | HostCommand::SetSubtitleDelay { .. }
            | HostCommand::SetSubtitlePosition { .. }
            | HostCommand::SetAudioDelay { .. }
            | HostCommand::SetAudioEqPreset { .. }
            | HostCommand::SetAudioChannels { .. }
            | HostCommand::SetLoop { .. }
            | HostCommand::CycleAspect
            | HostCommand::SetAspect { .. }
            | HostCommand::RotateMedia { .. }
            | HostCommand::ToggleHFlip
            | HostCommand::ToggleVFlip
            | HostCommand::SetVideoEq { .. }
            | HostCommand::ResetVideoEq
            | HostCommand::SetDeinterlace { .. }
            | HostCommand::TakeScreenshot
            | HostCommand::ToggleFullscreen
            | HostCommand::SetAlwaysOnTop { .. }
            | HostCommand::QueueRemove { .. }
            | HostCommand::QueueClear
            | HostCommand::QueuePlayIndex { .. }
            | HostCommand::SetQueueOrder { .. }
            | HostCommand::OpenSourceEntry { .. }
            | HostCommand::OpenSourceFolder { .. }
            | HostCommand::QueueAdd { .. }
            | HostCommand::SwitchVariant { .. }
            | HostCommand::ShowToast { .. }
            | HostCommand::ShowOsd { .. }
            | HostCommand::FocusSidebar { .. }
            | HostCommand::SetSources { .. }
            | HostCommand::RefreshSource { .. }
            | HostCommand::ProvideSourcePage { .. }
            | HostCommand::ResolveStream { .. }
            | HostCommand::SourceError { .. }
            | HostCommand::UpdateStreamContext { .. }
            | HostCommand::UpdateManifest { .. }
            | HostCommand::AttachSubtitle { .. }
            | HostCommand::AttachAudioTrack { .. }
            | HostCommand::SetMonitorLut { .. }
            | HostCommand::SetTimelineMeta { .. }
            | HostCommand::SetTimedText { .. }
            | HostCommand::SetTimedOverlay { .. }
            | HostCommand::AppendTimedCues { .. }
            | HostCommand::ClearTimedOverlay { .. }
            | HostCommand::EditAnnotation { .. }
            | HostCommand::ReadAnnotation { .. }
            | HostCommand::RequestOrigin { .. }
            | HostCommand::CheckDependency { .. }
            | HostCommand::DeliverText { .. }
            | HostCommand::ResolveDelivery { .. }
            | HostCommand::CopyToClipboard { .. }
            | HostCommand::ActivatePreset { .. }
            | HostCommand::PublishSourceSummaries { .. }
            | HostCommand::ExecuteScopedSubtitleTransfer { .. }
            | HostCommand::SubmitTranslatedSubtitle { .. }
            | HostCommand::Log { .. } => return false,
        }
        true
    }
}

const OPAQUE_COVER_AREA_THRESHOLD: f32 = 0.65;
const OPAQUE_COVER_OPACITY_THRESHOLD: f32 = 0.75;
const OPAQUE_COVER_GRID_N: usize = 32;

fn effective_fill_alpha(color: &Color, opacity: f32) -> f32 {
    if !opacity.is_finite() || opacity <= 0.0 {
        return 0.0;
    }
    let color_alpha = match color {
        Color::Hex(hex) if hex.len() == 9 => {
            u8::from_str_radix(&hex[7..9], 16).map_or(1.0, |a| f32::from(a) / 255.0)
        }
        _ => 1.0,
    };
    (color_alpha * opacity.clamp(0.0, 1.0)).clamp(0.0, 1.0)
}

fn clamp01(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn clamped_polygon_area(points: &[(f32, f32)]) -> f32 {
    if points.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0_f64;
    for i in 0..points.len() {
        let (x1, y1) = points[i];
        let (x2, y2) = points[(i + 1) % points.len()];
        let x1 = f64::from(clamp01(x1));
        let y1 = f64::from(clamp01(y1));
        let x2 = f64::from(clamp01(x2));
        let y2 = f64::from(clamp01(y2));
        sum += x1 * y2 - x2 * y1;
    }
    (sum.abs() * 0.5) as f32
}

fn point_in_polygon(px: f32, py: f32, pts: &[(f32, f32)]) -> bool {
    let n = pts.len();
    if n < 3 {
        return false;
    }
    let mut winding = 0i32;
    for i in 0..n {
        let (x1, y1) = pts[i];
        let (x2, y2) = pts[(i + 1) % n];
        if y1 <= py {
            if y2 > py && ((x2 - x1) * (py - y1) - (px - x1) * (y2 - y1)) > 0.0 {
                winding += 1;
            }
        } else if y2 <= py && ((x2 - x1) * (py - y1) - (px - x1) * (y2 - y1)) < 0.0 {
            winding -= 1;
        }
    }
    winding != 0
}

fn composite_rect(
    transmittance: &mut [f32; OPAQUE_COVER_GRID_N * OPAQUE_COVER_GRID_N],
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    alpha: f32,
) {
    if alpha <= 0.0 || x1 <= x0 || y1 <= y0 {
        return;
    }
    let keep = 1.0 - alpha;
    let n = OPAQUE_COVER_GRID_N as f32;
    let r_start = ((y0 * n - 0.5).floor().max(0.0) as usize).min(OPAQUE_COVER_GRID_N);
    let r_end = ((y1 * n).ceil().max(0.0) as usize).min(OPAQUE_COVER_GRID_N);
    let c_start = ((x0 * n - 0.5).floor().max(0.0) as usize).min(OPAQUE_COVER_GRID_N);
    let c_end = ((x1 * n).ceil().max(0.0) as usize).min(OPAQUE_COVER_GRID_N);
    for row in r_start..r_end {
        let cy = (row as f32 + 0.5) / n;
        if cy < y0 || cy > y1 {
            continue;
        }
        let base = row * OPAQUE_COVER_GRID_N;
        for col in c_start..c_end {
            let cx = (col as f32 + 0.5) / n;
            if cx >= x0 && cx <= x1 {
                transmittance[base + col] *= keep;
            }
        }
    }
}

/// Detects a single opaque viewport-covering overlay primitive (`area > 0.65 && opacity > 0.75`).
pub(crate) fn is_opaque_cover_node(node: &OverlayNode) -> bool {
    match node {
        OverlayNode::Box {
            x,
            y,
            w,
            h,
            fill: Some(fill),
            opacity,
            ..
        } => {
            let x0 = clamp01(*x);
            let y0 = clamp01(*y);
            let x1 = clamp01(x0 + clamp01(*w));
            let y1 = clamp01(y0 + clamp01(*h));
            let area = (x1 - x0) * (y1 - y0);
            area > OPAQUE_COVER_AREA_THRESHOLD
                && effective_fill_alpha(fill, *opacity) > OPAQUE_COVER_OPACITY_THRESHOLD
        }
        OverlayNode::Circle {
            x,
            y,
            r,
            fill: Some(fill),
            opacity,
            ..
        } => {
            let cx = clamp01(*x);
            let cy = clamp01(*y);
            let rn = clamp01(*r);
            cx - rn >= 0.0
                && cx + rn <= 1.0
                && cy - rn >= 0.0
                && cy + rn <= 1.0
                && (std::f32::consts::PI * rn * rn) > OPAQUE_COVER_AREA_THRESHOLD
                && effective_fill_alpha(fill, *opacity) > OPAQUE_COVER_OPACITY_THRESHOLD
        }
        OverlayNode::Polyline {
            points,
            fill: Some(fill),
            opacity,
            ..
        } => {
            points.len() >= 3
                && clamped_polygon_area(points) > OPAQUE_COVER_AREA_THRESHOLD
                && effective_fill_alpha(fill, *opacity) > OPAQUE_COVER_OPACITY_THRESHOLD
        }
        _ => false,
    }
}

/// Detects aggregate/composited opaque viewport coverage (`effective_opacity > 0.75` over
/// `> 65%` of `[0, 1] x [0, 1]`) across filled `Box`, `Circle`, `Polyline`, and `Bars`
/// primitives so tiled, stacked, or polygon covers cannot bypass the `ResetAppearance` escape net.
pub(crate) fn has_opaque_cover_nodes(nodes: &[OverlayNode]) -> bool {
    has_opaque_cover_iter(nodes.iter())
}

pub(crate) fn has_opaque_cover_node_refs(nodes: &[&OverlayNode]) -> bool {
    has_opaque_cover_iter(nodes.iter().copied())
}

fn composite_circle(
    transmittance: &mut [f32; OPAQUE_COVER_GRID_N * OPAQUE_COVER_GRID_N],
    x: f32,
    y: f32,
    r: f32,
    alpha: f32,
) {
    let rn = clamp01(r);
    if alpha <= 0.0 || rn <= 0.0 {
        return;
    }
    let n = OPAQUE_COVER_GRID_N as f32;
    let cx0 = clamp01(x);
    let cy0 = clamp01(y);
    let r2 = rn * rn;
    let keep = 1.0 - alpha;
    for row in 0..OPAQUE_COVER_GRID_N {
        let dy = (row as f32 + 0.5) / n - cy0;
        let dy2 = dy * dy;
        if dy2 > r2 {
            continue;
        }
        let base = row * OPAQUE_COVER_GRID_N;
        for col in 0..OPAQUE_COVER_GRID_N {
            let dx = (col as f32 + 0.5) / n - cx0;
            if dx * dx + dy2 <= r2 {
                transmittance[base + col] *= keep;
            }
        }
    }
}

fn composite_polyline(
    transmittance: &mut [f32; OPAQUE_COVER_GRID_N * OPAQUE_COVER_GRID_N],
    points: &[(f32, f32)],
    alpha: f32,
) {
    if alpha <= 0.0 {
        return;
    }
    let pts: Vec<(f32, f32)> = points
        .iter()
        .take(256)
        .map(|&(px, py)| (clamp01(px), clamp01(py)))
        .collect();
    let (mut min_x, mut max_x, mut min_y, mut max_y) = (1.0_f32, 0.0_f32, 1.0_f32, 0.0_f32);
    for &(px, py) in &pts {
        min_x = min_x.min(px);
        max_x = max_x.max(px);
        min_y = min_y.min(py);
        max_y = max_y.max(py);
    }
    let n = OPAQUE_COVER_GRID_N as f32;
    let keep = 1.0 - alpha;
    for row in 0..OPAQUE_COVER_GRID_N {
        let cy = (row as f32 + 0.5) / n;
        if cy < min_y || cy > max_y {
            continue;
        }
        let base = row * OPAQUE_COVER_GRID_N;
        for col in 0..OPAQUE_COVER_GRID_N {
            let cx = (col as f32 + 0.5) / n;
            if cx >= min_x && cx <= max_x && point_in_polygon(cx, cy, &pts) {
                transmittance[base + col] *= keep;
            }
        }
    }
}

fn composite_bars(
    transmittance: &mut [f32; OPAQUE_COVER_GRID_N * OPAQUE_COVER_GRID_N],
    rect: (f32, f32, f32, f32),
    values: &[f32],
    color: &Color,
    bg: Option<&Color>,
    opacity: f32,
) {
    let x0 = clamp01(rect.0);
    let y0 = clamp01(rect.1);
    let x1 = clamp01(x0 + clamp01(rect.2));
    let y1 = clamp01(y0 + clamp01(rect.3));
    if let Some(bg_col) = bg {
        composite_rect(
            transmittance,
            x0,
            y0,
            x1,
            y1,
            effective_fill_alpha(bg_col, opacity),
        );
    }
    let bar_alpha = effective_fill_alpha(color, opacity);
    if values.is_empty() || x1 <= x0 || y1 <= y0 || bar_alpha <= 0.0 {
        return;
    }
    let count = values.len().min(256);
    let span_x = x1 - x0;
    let span_y = y1 - y0;
    for (idx, &val) in values.iter().take(count).enumerate() {
        let ratio = clamp01(val);
        if ratio <= 0.0 {
            continue;
        }
        let bx0 = x0 + span_x * (idx as f32 / count as f32);
        let bx1 = x0 + span_x * ((idx + 1) as f32 / count as f32);
        let by0 = y1 - span_y * ratio;
        composite_rect(transmittance, bx0, by0, bx1, y1, bar_alpha);
    }
}

fn has_opaque_cover_iter<'a>(nodes: impl Iterator<Item = &'a OverlayNode> + Clone) -> bool {
    let mut has_filled = false;
    for node in nodes.clone() {
        if is_opaque_cover_node(node) {
            return true;
        }
        has_filled |= match node {
            OverlayNode::Box { fill: Some(_), .. }
            | OverlayNode::Circle { fill: Some(_), .. }
            | OverlayNode::Bars { .. } => true,
            OverlayNode::Polyline {
                fill: Some(_),
                points,
                ..
            } => points.len() >= 3,
            _ => false,
        };
    }
    if !has_filled {
        return false;
    }

    let mut transmittance = [1.0_f32; OPAQUE_COVER_GRID_N * OPAQUE_COVER_GRID_N];
    for node in nodes {
        match node {
            OverlayNode::Box {
                x,
                y,
                w,
                h,
                fill: Some(fill),
                opacity,
                ..
            } => {
                let x0 = clamp01(*x);
                let y0 = clamp01(*y);
                let x1 = clamp01(x0 + clamp01(*w));
                let y1 = clamp01(y0 + clamp01(*h));
                composite_rect(
                    &mut transmittance,
                    x0,
                    y0,
                    x1,
                    y1,
                    effective_fill_alpha(fill, *opacity),
                );
            }
            OverlayNode::Circle {
                x,
                y,
                r,
                fill: Some(fill),
                opacity,
                ..
            } => composite_circle(
                &mut transmittance,
                *x,
                *y,
                *r,
                effective_fill_alpha(fill, *opacity),
            ),
            OverlayNode::Polyline {
                points,
                fill: Some(fill),
                opacity,
                ..
            } if points.len() >= 3 => {
                composite_polyline(
                    &mut transmittance,
                    points,
                    effective_fill_alpha(fill, *opacity),
                );
            }
            OverlayNode::Bars {
                x,
                y,
                w,
                h,
                values,
                color,
                bg,
                opacity,
                ..
            } => composite_bars(
                &mut transmittance,
                (*x, *y, *w, *h),
                values,
                color,
                bg.as_ref(),
                *opacity,
            ),
            _ => {}
        }
    }

    let opaque_cells = transmittance
        .iter()
        .filter(|&&t| (1.0 - t) > OPAQUE_COVER_OPACITY_THRESHOLD)
        .count();
    (opaque_cells as f32 / (OPAQUE_COVER_GRID_N * OPAQUE_COVER_GRID_N) as f32)
        > OPAQUE_COVER_AREA_THRESHOLD
}

#[cfg(test)]
mod tests {
    use super::has_opaque_cover_nodes;
    use iris_api::{Color, OverlayNode};

    fn filled_box(x: f32, y: f32, w: f32, h: f32, opacity: f32) -> OverlayNode {
        OverlayNode::Box {
            x,
            y,
            w,
            h,
            fill: Some(Color::Dark),
            border: None,
            border_width: 0.0,
            radius: 0.0,
            opacity,
        }
    }

    #[test]
    fn detects_filled_polyline_tiled_boxes_and_stacked_semitransparent_covers() {
        // 1. Single filled Polyline covering viewport (even with closed: false) is detected.
        let filled_poly = OverlayNode::Polyline {
            points: vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)],
            color: Color::Dark,
            fill: Some(Color::Dark),
            width: 1.0,
            closed: false,
            opacity: 1.0,
        };
        assert!(has_opaque_cover_nodes(&[filled_poly]));

        // Unfilled Polyline outline is benign.
        let outline_poly = OverlayNode::Polyline {
            points: vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)],
            color: Color::White,
            fill: None,
            width: 1.0,
            closed: true,
            opacity: 1.0,
        };
        assert!(!has_opaque_cover_nodes(&[outline_poly]));

        // 2. Two tiled half-screen Boxes (each 0.50 <= 0.65) together cover 100%.
        let tiled = [
            filled_box(0.0, 0.0, 0.5, 1.0, 0.9),
            filled_box(0.5, 0.0, 0.5, 1.0, 0.9),
        ];
        assert!(has_opaque_cover_nodes(&tiled));

        // 3. Four stacked 0.74-opacity Boxes composite to 99.5% opacity > 0.75.
        let stacked = [
            filled_box(0.0, 0.0, 1.0, 1.0, 0.74),
            filled_box(0.0, 0.0, 1.0, 1.0, 0.74),
            filled_box(0.0, 0.0, 1.0, 1.0, 0.74),
            filled_box(0.0, 0.0, 1.0, 1.0, 0.74),
        ];
        assert!(has_opaque_cover_nodes(&stacked));
        // A single 0.74-opacity Box stays below the 0.75 threshold.
        assert!(!has_opaque_cover_nodes(&[filled_box(
            0.0, 0.0, 1.0, 1.0, 0.74
        )]));

        // 4. Transparent hex fill (#00000000) and benign guides are not flagged.
        let transparent_box = OverlayNode::Box {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
            fill: Some(Color::Hex("#00000000".into())),
            border: None,
            border_width: 0.0,
            radius: 0.0,
            opacity: 1.0,
        };
        assert!(!has_opaque_cover_nodes(&[transparent_box]));
        assert!(!has_opaque_cover_nodes(&[OverlayNode::Grid {
            cols: 3,
            rows: 3,
            color: Color::White,
            opacity: 1.0,
        }]));
        assert!(!has_opaque_cover_nodes(&[filled_box(
            0.05, 0.05, 0.25, 0.2, 0.95
        )]));
    }
}
