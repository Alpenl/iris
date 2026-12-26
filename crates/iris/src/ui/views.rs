//! Shared GPUI view helpers: `model_listener` adapter and pure domain-to-repaint
//! predicates guarding unnecessary frame invalidation (e.g. hidden fullscreen chrome).

use gpui::{App, Context, Entity, Window};
use iris_app::{PlaybackDomainChanges, PluginBatchOutcome, PluginDomainChanges};
use iris_core::library::Kind;
use iris_plugin_host::DirtySlots;

use super::WindowShell;

/// Bridges any GPUI element/action callback onto `Entity<WindowShell>` regardless of the rendering view.
pub(in crate::ui) fn model_listener<E: 'static>(
    model: &Entity<WindowShell>,
    f: impl Fn(&mut WindowShell, &E, &mut Window, &mut Context<WindowShell>) + 'static,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    let weak = model.downgrade();
    move |ev, window, cx| {
        let _ = weak.update(cx, |this, cx| f(this, ev, window, cx));
    }
}

#[inline]
pub(super) fn plugin_outcome_non_empty(out: &PluginBatchOutcome) -> bool {
    out.status_changed
        || out.claimed_playback
        || out.dirty_slots != Default::default()
        || out.domain != Default::default()
        || !out.effects.is_empty()
}

/// Pure predicate deciding whether a plugin batch outcome requires repainting the window.
pub(in crate::ui) const fn should_repaint_plugin_outcome(
    dirty: DirtySlots,
    status_changed: bool,
    domain: &PluginDomainChanges,
    dock_visible: bool,
    sidebar_plugins_visible: bool,
) -> bool {
    dirty.panels
        || dirty.theme
        || dirty.overlay
        || dirty.modal
        || dirty.sources
        || dirty.preset
        || (dirty.sidebar && sidebar_plugins_visible)
        || ((dirty.status || dirty.toolbar) && dock_visible)
        || status_changed
        || domain.theme_changed
        || domain.presets_changed
        || domain.close_overlays
        || domain.uninstalled_changed
        || domain.stream_meta_cleared
        || domain.favorites_changed
        || domain.catalog_changed
        || domain.consent_changed
        || domain.modal_changed
        || domain.playback_changed
        || domain.timeline_changed
        || domain.track_changed
        || domain.lut_changed
        || domain.overlay_changed
        || domain.annotations_changed
}

/// Pure predicate deciding whether a playback session update batch requires repainting the window.
pub(in crate::ui) const fn should_repaint_playback(
    changes: &PlaybackDomainChanges,
    timeline_ticked: bool,
    stats_refreshed: bool,
    dock_visible: bool,
    settings_open: bool,
    popover_open: bool,
    caption_visible: bool,
) -> bool {
    let is_audio = matches!(changes.media_kind, Some(Kind::Audio));
    changes.loaded_or_reconfigured
        || changes.other_session_changed
        || changes.buffering_changed
        || (changes.audio_devices_changed && settings_open)
        || changes.ended_settled
        || changes.error_surfaced
        || changes.duration_changed
        || changes.pause_or_speed_changed
        || changes.seeked
        || changes.seek_settled
        || changes.audio_track_changed
        || changes.subtitle_track_changed
        || changes.volume_changed
        || stats_refreshed
        || (changes.sub_text_changed && (is_audio || caption_visible))
        || (timeline_ticked && (dock_visible || is_audio))
        || (popover_open && changes.affects_transport_popover())
}

#[cfg(test)]
mod tests {
    use super::{should_repaint_playback, should_repaint_plugin_outcome};
    use iris_app::{PlaybackDomainChanges, PluginDomainChanges};
    use iris_core::library::Kind;
    use iris_plugin_host::DirtySlots;

    #[test]
    fn plugin_repaint_skips_hidden_sidebar_and_hidden_dock_slots() {
        let empty = PluginDomainChanges::default();
        let sb_slot = DirtySlots {
            sidebar: true,
            ..Default::default()
        };
        assert!(should_repaint_plugin_outcome(
            sb_slot, false, &empty, true, true
        ));
        assert!(!should_repaint_plugin_outcome(
            sb_slot, false, &empty, true, false
        ));

        let dock_slot = DirtySlots {
            status: true,
            toolbar: true,
            ..Default::default()
        };
        assert!(should_repaint_plugin_outcome(
            dock_slot, false, &empty, true, false
        ));
        assert!(!should_repaint_plugin_outcome(
            dock_slot, false, &empty, false, false
        ));

        assert!(should_repaint_plugin_outcome(
            DirtySlots {
                overlay: true,
                ..Default::default()
            },
            false,
            &empty,
            false,
            false,
        ));
        assert!(should_repaint_plugin_outcome(
            DirtySlots {
                modal: true,
                ..Default::default()
            },
            false,
            &empty,
            false,
            false,
        ));
        assert!(!should_repaint_plugin_outcome(
            DirtySlots::default(),
            false,
            &empty,
            true,
            true,
        ));
    }

    #[test]
    fn playback_repaint_skips_hidden_fullscreen_ticks_and_closed_settings_device_hotplug() {
        let idle_video = PlaybackDomainChanges {
            media_kind: Some(Kind::Video),
            ..Default::default()
        };
        // Fullscreen video with chrome hidden: timeline tick causes zero repaints.
        assert!(!should_repaint_playback(
            &idle_video,
            true,
            false,
            false,
            false,
            false,
            false
        ));
        // The first position after a seek must also re-anchor a visible reader
        // in an auxiliary window when no dock or timeline timer would repaint.
        let landed = PlaybackDomainChanges {
            seek_settled: true,
            ..idle_video
        };
        assert!(should_repaint_playback(
            &landed, false, false, false, false, false, false
        ));
        // Visible dock or active stats overlay still repaints.
        assert!(should_repaint_playback(
            &idle_video,
            true,
            false,
            true,
            false,
            false,
            false
        ));
        assert!(should_repaint_playback(
            &idle_video,
            false,
            true,
            false,
            false,
            false,
            false
        ));

        // Audio viewport card reflects timeline and live subtitle cues even when dock chrome is hidden.
        let idle_audio = PlaybackDomainChanges {
            media_kind: Some(Kind::Audio),
            ..Default::default()
        };
        assert!(should_repaint_playback(
            &idle_audio,
            true,
            false,
            false,
            false,
            false,
            false
        ));
        let audio_sub = PlaybackDomainChanges {
            sub_text_changed: true,
            ..idle_audio
        };
        assert!(should_repaint_playback(
            &audio_sub, false, false, false, false, false, false
        ));
        let video_sub = PlaybackDomainChanges {
            sub_text_changed: true,
            ..idle_video
        };
        assert!(!should_repaint_playback(
            &video_sub, false, false, false, false, false, false
        ));

        // Audio device hotplug only repaints when Settings or a transport popover is open.
        let devices = PlaybackDomainChanges {
            audio_devices_changed: true,
            ..idle_video
        };
        assert!(!should_repaint_playback(
            &devices, false, false, true, false, false, false
        ));
        assert!(should_repaint_playback(
            &devices, false, false, false, true, false, false
        ));
        assert!(should_repaint_playback(
            &devices, false, false, false, false, true, false
        ));
    }
}
