//! Headless execution context and pure domain change / side-effect
//! descriptors for [`super::PluginController`].
//!
//! Intentionally free of window-visibility flags and GPUI repaint predicates
//! (those live exclusively in `crates/iris`).

use std::time::Duration;

use iris_api::v2::Id;
use iris_core::catalog::{QueueOrder, SidebarMode};
use iris_core::ownership::{AutomationOwner, ControlledStateKey, SessionOwnership};
use iris_core::settings::Settings;
use iris_core::store::Store;
use iris_plugin_host::DirtySlots;

use super::sources::ActiveSource;
pub use crate::playback::{PlayerProgress, SessionPort};

/// Disjoint sibling domain state borrowed while executing [`super::PluginController`] operations.
pub struct PluginContext<'a, P: SessionPort> {
    pub player: &'a mut P,
    pub store: &'a mut Store,
    pub settings: &'a Settings,
    pub active_source: &'a mut ActiveSource,
    pub ownership: Option<&'a mut SessionOwnership>,
}

/// Pure domain change summary produced by [`super::PluginController`].
///
/// Describes *what* domain state mutated without naming UI regions or reading window visibility.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PluginDomainChanges {
    pub locations_reloaded: bool,
    pub catalog_changed: bool,
    /// A continuation of the current listing started or finished, including failure.
    pub catalog_pagination: bool,
    pub favorites_changed: bool,
    pub theme_changed: bool,
    pub presets_changed: bool,
    pub modal_changed: bool,
    pub consent_changed: bool,
    pub close_overlays: bool,
    pub stream_meta_cleared: bool,
    pub playback_changed: bool,
    pub timeline_changed: bool,
    pub track_changed: bool,
    pub lut_changed: bool,
    pub overlay_changed: bool,
    pub annotations_changed: bool,
    pub uninstalled_changed: bool,
    pub workbench_region_changed: bool,
}

impl PluginDomainChanges {
    pub const fn merge(self, other: Self) -> Self {
        Self {
            locations_reloaded: self.locations_reloaded || other.locations_reloaded,
            catalog_changed: self.catalog_changed || other.catalog_changed,
            catalog_pagination: self.catalog_pagination || other.catalog_pagination,
            favorites_changed: self.favorites_changed || other.favorites_changed,
            theme_changed: self.theme_changed || other.theme_changed,
            presets_changed: self.presets_changed || other.presets_changed,
            modal_changed: self.modal_changed || other.modal_changed,
            consent_changed: self.consent_changed || other.consent_changed,
            close_overlays: self.close_overlays || other.close_overlays,
            stream_meta_cleared: self.stream_meta_cleared || other.stream_meta_cleared,
            playback_changed: self.playback_changed || other.playback_changed,
            timeline_changed: self.timeline_changed || other.timeline_changed,
            track_changed: self.track_changed || other.track_changed,
            lut_changed: self.lut_changed || other.lut_changed,
            overlay_changed: self.overlay_changed || other.overlay_changed,
            annotations_changed: self.annotations_changed || other.annotations_changed,
            uninstalled_changed: self.uninstalled_changed || other.uninstalled_changed,
            workbench_region_changed: self.workbench_region_changed
                || other.workbench_region_changed,
        }
    }
}

/// Minimal ordered platform/cross-controller side effects emitted by [`super::PluginController`].
#[derive(Clone, Debug, PartialEq)]
pub enum PluginSideEffect {
    ShowToast {
        message: String,
        is_error: bool,
    },
    ShowOsd {
        message: String,
    },
    FocusSidebar {
        open: Option<bool>,
        mode: Option<SidebarMode>,
    },
    CopyToClipboard {
        text: String,
    },
    PluginUninstalled(String),
    ActivatePluginPreset {
        plugin_id: String,
        active: bool,
    },
    SetAlwaysOnTop {
        enabled: bool,
    },
    QueueRemove {
        index: u32,
    },
    QueueClear,
    QueuePlayIndex {
        index: u32,
    },
    SetQueueOrder {
        order: QueueOrder,
    },
    QueueAdd {
        items: Vec<super::QueuedSourceEntry>,
        play_next: bool,
    },
    OpenSourceEntry {
        start: Option<iris_api::v2::source::PlaybackStart>,
        plugin_id: String,
        source_id: String,
        entry_id: String,
        variant: Option<String>,
        title: Option<String>,
    },
    OpenSourceFolder {
        plugin_id: String,
        source_id: String,
        folder_id: Option<String>,
    },
    SwitchVariant {
        variant_id: String,
    },
    StepMedia {
        delta: isize,
        wrap: bool,
    },
    RefreshSource {
        plugin_id: String,
        source_id: String,
    },
    TakeScreenshot,
    ToggleFullscreen,
    OpenExternalUrl(String),
    ScheduleBrowseTimeout {
        plugin_id: String,
        request_id: Id,
        timeout: Duration,
    },
    ScheduleResolveTimeout {
        plugin_id: String,
        request_id: Id,
        timeout: Duration,
    },
    MediaResolveStarted,
    MediaLoadCancelled,
    MediaOpenSucceeded,
    MediaOpenFailed {
        show_toast: bool,
    },
    PlaybackStopped,
    ScheduleOverlayWake {
        delay: Duration,
    },
    ClearOverlayWake,
    ClearOwnerGlyphs(String),
    ClearAllGlyphs,
    ResetThumbnails,
    ResetSourceThumbnails,
    AutomationConflict {
        key: ControlledStateKey,
        active_owner: AutomationOwner,
        challenger: AutomationOwner,
    },
    SubtitleTranslationStarted {
        grant_id: Id,
        request_id: Id,
        track_id: i64,
        track_revision: u64,
    },
}

/// Crate-internal playback pause/resume transition recorded during a plugin batch so
/// `AppModel::reconcile_plugin_outcome` can synchronize `PlaybackOrchestrator`'s yield tracking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PluginPlaybackMutation {
    Resumed,
    Paused { superseded_unpause: bool },
    Toggled { was_paused: bool, was_ended: bool },
    Stopped,
}

/// Complete domain delta and ordered side-effect batch returned by [`super::PluginController`].
#[derive(Default, Debug)]
pub struct PluginBatchOutcome {
    pub dirty_slots: DirtySlots,
    pub status_changed: bool,
    /// `true` when a plugin playback command explicitly resumed timed (`Video` / `Audio`)
    /// playback and should yield any actively playing sibling windows.
    pub claimed_playback: bool,
    pub(crate) playback_mutation: Option<PluginPlaybackMutation>,
    pub(crate) speed_mutated: bool,
    pub domain: PluginDomainChanges,
    pub effects: Vec<PluginSideEffect>,
}

impl PluginBatchOutcome {
    pub fn merge(&mut self, mut other: Self) {
        self.dirty_slots.merge(other.dirty_slots);
        self.status_changed |= other.status_changed;
        self.speed_mutated |= other.speed_mutated;
        if let Some(next) = other.playback_mutation {
            let had_unpause = self.claimed_playback
                || matches!(
                    self.playback_mutation,
                    Some(
                        PluginPlaybackMutation::Resumed
                            | PluginPlaybackMutation::Toggled {
                                was_paused: true,
                                ..
                            }
                            | PluginPlaybackMutation::Toggled {
                                was_ended: true,
                                ..
                            }
                    )
                );
            let merged = match (self.playback_mutation, next) {
                (
                    Some(PluginPlaybackMutation::Resumed),
                    PluginPlaybackMutation::Paused { .. } | PluginPlaybackMutation::Toggled { .. },
                ) => PluginPlaybackMutation::Paused {
                    superseded_unpause: true,
                },
                (
                    Some(PluginPlaybackMutation::Paused {
                        superseded_unpause: prev_sup,
                    }),
                    PluginPlaybackMutation::Paused { superseded_unpause },
                ) => PluginPlaybackMutation::Paused {
                    superseded_unpause: prev_sup || superseded_unpause,
                },
                (
                    Some(PluginPlaybackMutation::Paused { .. }),
                    PluginPlaybackMutation::Toggled { .. },
                ) => PluginPlaybackMutation::Resumed,
                (
                    Some(PluginPlaybackMutation::Toggled {
                        was_paused,
                        was_ended,
                    }),
                    PluginPlaybackMutation::Toggled { .. },
                ) => {
                    if was_paused || was_ended {
                        PluginPlaybackMutation::Paused {
                            superseded_unpause: true,
                        }
                    } else {
                        PluginPlaybackMutation::Resumed
                    }
                }
                (_, PluginPlaybackMutation::Paused { superseded_unpause }) => {
                    PluginPlaybackMutation::Paused {
                        superseded_unpause: superseded_unpause || had_unpause,
                    }
                }
                (_, other_mut) => other_mut,
            };
            self.claimed_playback = match merged {
                PluginPlaybackMutation::Resumed => self.claimed_playback || other.claimed_playback,
                PluginPlaybackMutation::Paused { .. } | PluginPlaybackMutation::Stopped => false,
                PluginPlaybackMutation::Toggled { .. } => other.claimed_playback,
            };
            self.playback_mutation = Some(merged);
        } else {
            self.claimed_playback |= other.claimed_playback;
        }
        self.domain = self.domain.merge(other.domain);
        self.effects.append(&mut other.effects);
    }

    pub fn push_toast(&mut self, message: impl Into<String>, is_error: bool) {
        self.effects.push(PluginSideEffect::ShowToast {
            message: message.into(),
            is_error,
        });
    }
}

/// Outcome of routing a user-submitted stream URL through matching `UrlResolver` plugins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenUrlOutcome {
    ResolvedByPlugin,
    OpenDirect { url: String },
    ValidationError(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_outcome_merge_composes_same_batch_resume_and_toggle_without_clobber() {
        let mut out = PluginBatchOutcome {
            claimed_playback: true,
            playback_mutation: Some(PluginPlaybackMutation::Resumed),
            ..Default::default()
        };
        let toggle = PluginBatchOutcome {
            claimed_playback: true,
            playback_mutation: Some(PluginPlaybackMutation::Toggled {
                was_paused: true,
                was_ended: false,
            }),
            ..Default::default()
        };
        out.merge(toggle);
        assert_eq!(
            out.playback_mutation,
            Some(PluginPlaybackMutation::Paused {
                superseded_unpause: true
            })
        );
        assert!(!out.claimed_playback);

        // Two toggles in one batch from paused state also settle to Paused { superseded_unpause: true }.
        let mut two_toggles = PluginBatchOutcome {
            claimed_playback: true,
            playback_mutation: Some(PluginPlaybackMutation::Toggled {
                was_paused: true,
                was_ended: false,
            }),
            ..Default::default()
        };
        two_toggles.merge(PluginBatchOutcome {
            claimed_playback: true,
            playback_mutation: Some(PluginPlaybackMutation::Toggled {
                was_paused: true,
                was_ended: false,
            }),
            ..Default::default()
        });
        assert_eq!(
            two_toggles.playback_mutation,
            Some(PluginPlaybackMutation::Paused {
                superseded_unpause: true
            })
        );
        assert!(!two_toggles.claimed_playback);

        // Pause followed by Toggle settles to Resumed.
        let mut pause_then_toggle = PluginBatchOutcome {
            claimed_playback: false,
            playback_mutation: Some(PluginPlaybackMutation::Paused {
                superseded_unpause: false,
            }),
            ..Default::default()
        };
        pause_then_toggle.merge(PluginBatchOutcome {
            claimed_playback: false,
            playback_mutation: Some(PluginPlaybackMutation::Toggled {
                was_paused: false,
                was_ended: false,
            }),
            ..Default::default()
        });
        assert_eq!(
            pause_then_toggle.playback_mutation,
            Some(PluginPlaybackMutation::Resumed)
        );
    }
}
