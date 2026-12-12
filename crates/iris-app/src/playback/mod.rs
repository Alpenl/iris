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
mod state;
mod view;

pub use actions::{
    audio_channels_label, audio_channels_label_for, audio_eq_preset_label,
    audio_eq_preset_label_for, deinterlace_label, deinterlace_label_for, video_eq_profile_label,
    video_eq_profile_label_for,
};
pub use ports::{
    EofOutcome, EqChannel, MediaKeyInput, MediaKeyOutcome, NowPlayingSnapshot,
    PlaybackActionOutcome, PlaybackDomainChanges, PlaybackEventReport, PlayerProgress, SessionPort,
    SubtitleFlushOutcome, aspect_label, aspect_label_for, player_action_error_label,
    player_action_error_label_for, track_label, track_label_for,
};
pub use shutdown::{VideoAttachSlot, WindowShutdownCoordinator};
pub use slideshow::{SlideshowContext, SlideshowInterval, SlideshowState, SlideshowTick};
pub use state::{
    NOW_PLAYING_MIN_INTERVAL, PendingSubtitles, PlaybackController, PlaybackOrchestrator,
    STATS_REFRESH_INTERVAL, VOLUME_ANNOUNCE_WINDOW, compute_now_playing,
    should_prevent_display_sleep, should_recover_after_gpu_reset, split_open_paths,
};
pub use view::PlaybackView;

#[cfg(test)]
mod tests;
