use crate::actor::Update;
use crate::hub::Binding;
use iris_api::{
    OverlayNode, PluginModal, SidebarPanel, StatusBadge, ToolbarButton, UiThemeSpec,
    v2::{Capability, HostCommand},
};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MIN_THEME_UPDATE_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DirtySlots {
    pub sidebar: bool,
    pub status: bool,
    pub toolbar: bool,
    pub overlay: bool,
    pub theme: bool,
    pub modal: bool,
    pub sources: bool,
}
impl DirtySlots {
    pub const fn all() -> Self {
        Self {
            sidebar: true,
            status: true,
            toolbar: true,
            overlay: true,
            theme: true,
            modal: true,
            sources: true,
        }
    }
    pub fn merge(&mut self, o: Self) {
        self.sidebar |= o.sidebar;
        self.status |= o.status;
        self.toolbar |= o.toolbar;
        self.overlay |= o.overlay;
        self.theme |= o.theme;
        self.modal |= o.modal;
        self.sources |= o.sources;
    }
    pub const fn should_notify_ui(self, fullscreen: bool, chrome: bool, sidebar: bool) -> bool {
        if fullscreen && !chrome && !sidebar {
            self.overlay || self.modal || self.theme
        } else {
            self.overlay
                || self.modal
                || self.theme
                || self.sources
                || self.status
                || self.toolbar
                || (self.sidebar && sidebar)
        }
    }
}
struct Slot {
    update: Arc<Update>,
    index: usize,
}
impl Slot {
    fn command(&self) -> &HostCommand {
        &self.update.commands[self.index]
    }
}
enum ThemeSlotState {
    Manifest,
    Runtime(Slot),
    Cleared,
}
pub(super) struct Slots {
    pub binding: Arc<Binding>,
    sidebar: Option<Slot>,
    status: Option<Slot>,
    toolbar: Option<Slot>,
    overlay: Option<Slot>,
    modal: Option<Slot>,
    theme: ThemeSlotState,
    last_theme_update: Option<Instant>,
    pub modal_order: u64,
}
impl Slots {
    pub(crate) fn new(binding: Arc<Binding>) -> Self {
        Self {
            binding,
            sidebar: None,
            status: None,
            toolbar: None,
            overlay: None,
            modal: None,
            theme: ThemeSlotState::Manifest,
            last_theme_update: None,
            modal_order: 0,
        }
    }
    pub(crate) fn sidebar(&self) -> Option<&SidebarPanel> {
        match self.sidebar.as_ref()?.command() {
            HostCommand::SetSidebar { panel } => panel.as_deref(),
            _ => None,
        }
    }
    pub(crate) fn statuses(&self) -> Vec<&StatusBadge> {
        match self.status.as_ref().map(Slot::command) {
            Some(HostCommand::SetStatus { badge }) => badge.as_deref().into_iter().collect(),
            Some(HostCommand::SetStatuses { badges }) => badges.iter().collect(),
            _ => Vec::new(),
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
    pub(crate) fn clear_overlay(&mut self) -> bool {
        self.overlay.take().is_some()
    }
    pub(crate) fn has_opaque_cover(&self) -> bool {
        self.overlay().iter().any(is_opaque_cover_node)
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
        match &self.theme {
            ThemeSlotState::Manifest => self.binding.manifest.theme.as_ref(),
            ThemeSlotState::Runtime(slot) => match slot.command() {
                HostCommand::SetTheme { theme } => theme.as_deref(),
                _ => None,
            },
            ThemeSlotState::Cleared => None,
        }
    }
    pub(crate) fn dismiss_modal(&mut self) {
        self.modal = None;
    }
    pub(crate) fn apply(
        &mut self,
        update: &Arc<Update>,
        index: usize,
        order: u64,
        is_selected_theme: bool,
        dirty: &mut DirtySlots,
    ) -> bool {
        let slot = || Slot {
            update: update.clone(),
            index,
        };
        match &update.commands[index] {
            HostCommand::SetSidebar { panel } => {
                if self.sidebar() != panel.as_deref() {
                    dirty.sidebar = true;
                    self.sidebar = panel.as_ref().map(|_| slot());
                }
            }
            HostCommand::SetStatus { badge } => {
                let next: Vec<&StatusBadge> = badge.as_deref().into_iter().collect();
                if self.statuses() != next {
                    dirty.status = true;
                    self.status = badge.as_ref().map(|_| slot());
                }
            }
            HostCommand::SetStatuses { badges } => {
                let next: Vec<&StatusBadge> = badges.iter().collect();
                if self.statuses() != next {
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
                let changed = self.theme() != theme.as_deref();
                if changed {
                    let now = Instant::now();
                    if self
                        .last_theme_update
                        .is_some_and(|prev| now.duration_since(prev) < MIN_THEME_UPDATE_INTERVAL)
                    {
                        log::warn!(
                            "rate-limiting rapid SetTheme updates from plugin {}",
                            self.binding.manifest.id
                        );
                        return true;
                    }
                    self.last_theme_update = Some(now);
                    if is_selected_theme {
                        dirty.theme = true;
                    }
                }
                self.theme = if theme.is_some() {
                    ThemeSlotState::Runtime(slot())
                } else {
                    ThemeSlotState::Cleared
                };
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
            | HostCommand::SetTimedOverlay { .. }
            | HostCommand::AppendTimedCues { .. }
            | HostCommand::ClearTimedOverlay { .. }
            | HostCommand::EditAnnotation { .. }
            | HostCommand::ReadAnnotation { .. }
            | HostCommand::RequestOrigin { .. }
            | HostCommand::CopyToClipboard { .. }
            | HostCommand::Log { .. } => return false,
        }
        true
    }
}

/// Detects an opaque viewport-covering overlay primitive (`w * h > 0.65 && fill && opacity > 0.75`)
/// so the `ResetAppearance` escape net can disable hijacking overlay plugins without touching
/// benign wireframe guides.
pub(crate) fn is_opaque_cover_node(node: &OverlayNode) -> bool {
    match node {
        OverlayNode::Box {
            w,
            h,
            fill,
            opacity,
            ..
        } => fill.is_some() && (*w * *h) > 0.65 && *opacity > 0.75,
        OverlayNode::Circle {
            r, fill, opacity, ..
        } => fill.is_some() && (std::f32::consts::PI * *r * *r) > 0.65 && *opacity > 0.75,
        _ => false,
    }
}
