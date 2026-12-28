//! Headless playback orchestration vertical slice (`crates/iris-app/src/playback/`).
//!
//! Owns `Session`, `load_generation` fencing, `PendingSubtitles`, `MediaStats` cache,
//! track/volume OSD announcement flags, GPU reset recovery evaluation, sleep-preventer
//! and NowPlaying target computation, narrow one-shot `VideoAttachSlot` issuance, and
//! the explicit two-phase `WindowShutdownCoordinator`.

mod actions;
mod events;
mod folder_skip;
mod ports;
mod shutdown;
mod slideshow;
mod speed_boost;
mod state;
mod view;

pub use crate::i18n::{
    aspect_label, audio_channels_label, audio_eq_preset_label, audio_passthrough_label,
    deinterlace_label, player_action_error_label, track_detail, track_name, video_eq_profile_label,
};
pub use actions::{format_audio_delay, format_sub_delay};
pub use ports::{
    CompletedScreenshot, EofOutcome, EqChannel, MediaKeyInput, MediaKeyOutcome, NowPlayingSnapshot,
    PlaybackActionOutcome, PlaybackDomainChanges, PlaybackEventReport, PlayerProgress, SessionPort,
    SubtitleFlushOutcome, controlled_state_key_for_command,
};
pub use shutdown::{VideoAttachSlot, WindowShutdownCoordinator};
pub use slideshow::{SlideshowContext, SlideshowInterval, SlideshowState, SlideshowTick};
pub use speed_boost::{
    HOLD_RIGHT_SPEED_BOOST_DELAY, SpeedBoostCancelReason, SpeedBoostInputOutcome, SpeedBoostTrigger,
};
pub use state::{
    AutomationContext, LocalOpenIntent, NOW_PLAYING_MIN_INTERVAL, PendingSubtitle,
    PendingSubtitles, PlaybackClaimState, PlaybackController, PlaybackOrchestrator, QueueReplay,
    STATS_REFRESH_INTERVAL, VOLUME_ANNOUNCE_WINDOW, compute_now_playing, is_actively_playing,
    should_prevent_display_sleep, should_recover_after_gpu_reset,
};
pub use view::{PlaybackView, ReadableSubtitleTrack};

#[cfg(test)]
mod tests;
