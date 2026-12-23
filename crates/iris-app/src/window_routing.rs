//! Pure multi-window occupancy classification and media-open routing policy.
//!
//! Keeps all multi-window routing decisions headless and unit-testable in `iris-app`
//! without depending on `gpui` or native window handles.

use std::path::PathBuf;

use iris_core::library::{self, Kind};

/// Playback occupancy state of one application window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowOccupancy {
    /// No media loaded, no load in flight, and no failed-media error card.
    Idle,
    /// Last media open failed (error card displayed).
    Failed,
    /// Still photo currently displayed.
    Photo,
    /// Audio track loaded and currently paused or ended.
    AudioPaused,
    /// Audio track loaded and actively playing.
    AudioPlaying,
    /// Video loaded (playing, paused, or ended — active watching session).
    Video,
    /// Local, remote, or plugin media load currently in flight.
    Loading,
}

impl WindowOccupancy {
    /// Classifies a window's occupancy from its playback & load state.
    pub const fn from_state(
        kind: Option<Kind>,
        loaded: bool,
        paused: bool,
        ended: bool,
        load_in_flight: bool,
        has_error: bool,
    ) -> Self {
        if load_in_flight {
            return Self::Loading;
        }
        if loaded {
            return match kind {
                Some(Kind::Video) => Self::Video,
                Some(Kind::Audio) if !paused && !ended => Self::AudioPlaying,
                Some(Kind::Audio) => Self::AudioPaused,
                Some(Kind::Photo) => Self::Photo,
                None => Self::Idle,
            };
        }
        if has_error {
            Self::Failed
        } else if kind.is_some() {
            Self::Loading
        } else {
            Self::Idle
        }
    }

    /// Returns `true` when opening new external/explicit media should spawn a new
    /// window instead of overwriting this window's active media session.
    ///
    /// Protected states: active video (playing or paused), actively playing audio,
    /// a displayed still photo (photo opens cascade into a new window), or an
    /// in-flight media load. Idle, failed error cards, and paused audio windows
    /// remain reusable on external/explicit opens.
    pub const fn is_protected(self) -> bool {
        matches!(
            self,
            Self::Video | Self::AudioPlaying | Self::Photo | Self::Loading
        )
    }

    /// Returns `true` when a non-focused background window can be reused by an external
    /// OS open without clobbering user content (only empty or failed-error windows).
    pub const fn is_background_reusable(self) -> bool {
        matches!(self, Self::Idle | Self::Failed)
    }

    /// Returns `true` when a window currently holds timed media capable of attaching
    /// standalone subtitle sidecars.
    pub const fn prefers_subtitles(self) -> bool {
        matches!(self, Self::Video | Self::AudioPlaying | Self::AudioPaused)
    }
}

/// Origin of a media/file/URL open request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenOrigin {
    /// External OS open (macOS Finder / Dock / `on_open_urls`, Windows single-instance IPC / argv).
    ExternalOs,
    /// Explicit in-app open (`File → Open`, `Open Folder`, `Open URL`, Recent item click).
    InAppExplicit,
    /// Drag-and-drop onto a specific window.
    DropOnWindow,
    /// In-window navigation (Prev/Next, EOF auto-next, Slideshow, Filmstrip,
    /// Sidebar Files/Sources/Queue click, Retry, plugin action).
    InWindowNav,
    /// User explicitly requested a new window (`Cmd/Ctrl+N` or right-click "Open in New Window").
    ForceNewWindow,
}

/// Semantic category of an incoming path batch before routing to a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenBatchTarget {
    /// Empty or whitespace-only batch.
    Empty,
    /// One or more `.irisplugin` packages (no media files or folders).
    PluginPackageOnly,
    /// One or more standalone subtitle sidecars (no media files or folders).
    SubtitlesOnly,
    /// Contains playable media, folder(s), playlist(s), mixed media + subtitles, or URL/URI.
    Media,
}

/// Returns `true` when `path` carries the `.irisplugin` package extension.
pub fn is_plugin_package_path(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("irisplugin"))
}

/// Classifies an incoming list of local file/folder paths for multi-window routing.
pub fn classify_open_paths(paths: &[PathBuf]) -> OpenBatchTarget {
    let mut saw_any = false;
    let mut all_plugins = true;
    let mut all_subtitles = true;

    for path in paths {
        if path.as_os_str().is_empty() {
            continue;
        }
        saw_any = true;
        let is_plugin = is_plugin_package_path(path);
        let is_sub = library::is_subtitle(path);
        all_plugins &= is_plugin;
        all_subtitles &= is_sub;
    }

    if !saw_any {
        OpenBatchTarget::Empty
    } else if all_plugins {
        OpenBatchTarget::PluginPackageOnly
    } else if all_subtitles {
        OpenBatchTarget::SubtitlesOnly
    } else {
        OpenBatchTarget::Media
    }
}

/// Routing verdict returned by [`route_open_request`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenRouteDecision {
    /// Handle in the initiating window (`current_index`).
    UseCurrentWindow,
    /// Reuse an existing window at the given index into `occupancies_mru`.
    ReuseWindow(usize),
    /// Open a brand-new cascaded window for this request.
    OpenNewWindow,
    /// Attach standalone subtitles to the window at the given index into `occupancies_mru`.
    AttachSubtitles(usize),
    /// Open the `.irisplugin` permission review modal in the window at the given index.
    ReviewPluginPackage(usize),
    /// Empty batch — simply activate/focus the app.
    ActivateOnly,
}

/// Decides which window handles an open request given:
/// - `origin`: where the open request originated
/// - `target`: semantic batch kind (media, standalone subtitles, `.irisplugin`, empty)
/// - `current_index`: index of the initiating/dropped-on window inside `occupancies_mru` (if in-app)
/// - `occupancies_mru`: open windows ordered from most-recently-focused (`0`) to least-recently-focused.
pub fn route_open_request(
    origin: OpenOrigin,
    target: OpenBatchTarget,
    current_index: Option<usize>,
    occupancies_mru: &[WindowOccupancy],
) -> OpenRouteDecision {
    let valid_current = current_index.filter(|&ix| ix < occupancies_mru.len());

    match target {
        OpenBatchTarget::Empty => match origin {
            // Double-clicking the app icon while the focused window is busy
            // (video/audio playing, photo displayed, or a load in flight) opens a
            // fresh empty window to browse from instead of just re-activating the
            // busy one (#321).
            OpenOrigin::ExternalOs
                if occupancies_mru
                    .first()
                    .is_some_and(|occ| occ.is_protected()) =>
            {
                OpenRouteDecision::OpenNewWindow
            }
            _ => OpenRouteDecision::ActivateOnly,
        },

        OpenBatchTarget::PluginPackageOnly => {
            if let Some(ix) = valid_current {
                OpenRouteDecision::ReviewPluginPackage(ix)
            } else if !occupancies_mru.is_empty() {
                OpenRouteDecision::ReviewPluginPackage(0)
            } else {
                OpenRouteDecision::OpenNewWindow
            }
        }

        OpenBatchTarget::SubtitlesOnly => match origin {
            OpenOrigin::ForceNewWindow => OpenRouteDecision::OpenNewWindow,
            OpenOrigin::DropOnWindow | OpenOrigin::InAppExplicit | OpenOrigin::InWindowNav => {
                if let Some(ix) = valid_current {
                    OpenRouteDecision::AttachSubtitles(ix)
                } else if !occupancies_mru.is_empty() {
                    OpenRouteDecision::AttachSubtitles(0)
                } else {
                    OpenRouteDecision::OpenNewWindow
                }
            }
            OpenOrigin::ExternalOs => {
                if let Some(ix) = occupancies_mru
                    .iter()
                    .position(|occ| occ.prefers_subtitles())
                {
                    OpenRouteDecision::AttachSubtitles(ix)
                } else if !occupancies_mru.is_empty() {
                    OpenRouteDecision::AttachSubtitles(0)
                } else {
                    OpenRouteDecision::OpenNewWindow
                }
            }
        },

        OpenBatchTarget::Media => match origin {
            OpenOrigin::ForceNewWindow => OpenRouteDecision::OpenNewWindow,

            OpenOrigin::InWindowNav => {
                if valid_current.is_some() {
                    OpenRouteDecision::UseCurrentWindow
                } else if !occupancies_mru.is_empty() {
                    OpenRouteDecision::ReuseWindow(0)
                } else {
                    OpenRouteDecision::OpenNewWindow
                }
            }

            OpenOrigin::InAppExplicit | OpenOrigin::DropOnWindow => match valid_current {
                Some(ix) if !occupancies_mru[ix].is_protected() => {
                    OpenRouteDecision::UseCurrentWindow
                }
                _ => OpenRouteDecision::OpenNewWindow,
            },

            OpenOrigin::ExternalOs => {
                let Some(&mru) = occupancies_mru.first() else {
                    return OpenRouteDecision::OpenNewWindow;
                };
                // Focused/MRU window is reusable (Idle, Failed, AudioPaused) -> reuse it.
                if !mru.is_protected() {
                    return OpenRouteDecision::ReuseWindow(0);
                }
                // Focused window is protected (Video / AudioPlaying / Photo / Loading).
                // Reuse an already-empty/failed background window if present, without
                // overwriting a background Photo or paused-audio window.
                if let Some(idle_ix) = occupancies_mru
                    .iter()
                    .enumerate()
                    .skip(1)
                    .find_map(|(ix, occ)| occ.is_background_reusable().then_some(ix))
                {
                    OpenRouteDecision::ReuseWindow(idle_ix)
                } else {
                    OpenRouteDecision::OpenNewWindow
                }
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use iris_core::library::Kind;

    use super::{
        OpenBatchTarget, OpenOrigin, OpenRouteDecision, WindowOccupancy, classify_open_paths,
        route_open_request,
    };

    #[test]
    fn occupancy_classification_matches_approved_protection_scope() {
        // Idle & failed error cards are reusable.
        assert_eq!(
            WindowOccupancy::from_state(None, false, false, false, false, false),
            WindowOccupancy::Idle
        );
        assert!(!WindowOccupancy::Idle.is_protected());
        assert_eq!(
            WindowOccupancy::from_state(None, false, false, false, false, true),
            WindowOccupancy::Failed
        );
        assert!(!WindowOccupancy::Failed.is_protected());

        // Still photos and paused/ended audio differ: photo windows are protected
        // (photo opens cascade into a new window), paused audio stays reusable.
        assert_eq!(
            WindowOccupancy::from_state(Some(Kind::Photo), true, true, false, false, false),
            WindowOccupancy::Photo
        );
        assert!(WindowOccupancy::Photo.is_protected());
        assert_eq!(
            WindowOccupancy::from_state(Some(Kind::Audio), true, true, false, false, false),
            WindowOccupancy::AudioPaused
        );
        assert!(!WindowOccupancy::AudioPaused.is_protected());
        assert_eq!(
            WindowOccupancy::from_state(Some(Kind::Audio), true, false, true, false, false),
            WindowOccupancy::AudioPaused
        );

        // Video (playing or paused), actively playing audio, and in-flight loads are protected.
        assert_eq!(
            WindowOccupancy::from_state(Some(Kind::Video), true, false, false, false, false),
            WindowOccupancy::Video
        );
        assert!(WindowOccupancy::Video.is_protected());
        assert_eq!(
            WindowOccupancy::from_state(Some(Kind::Video), true, true, false, false, false),
            WindowOccupancy::Video
        );
        assert_eq!(
            WindowOccupancy::from_state(Some(Kind::Audio), true, false, false, false, false),
            WindowOccupancy::AudioPlaying
        );
        assert!(WindowOccupancy::AudioPlaying.is_protected());
        assert_eq!(
            WindowOccupancy::from_state(Some(Kind::Photo), true, true, false, true, false),
            WindowOccupancy::Loading
        );
        assert!(WindowOccupancy::Loading.is_protected());
    }

    #[test]
    fn opening_media_with_kind_is_classified_as_loading_and_protected() {
        for kind in [Kind::Video, Kind::Audio, Kind::Photo] {
            let occ = WindowOccupancy::from_state(Some(kind), false, false, false, false, false);
            assert_eq!(occ, WindowOccupancy::Loading);
            assert!(occ.is_protected());
            assert!(!occ.is_background_reusable());
            // An explicit failure still classifies as Failed even if `kind` is retained.
            assert_eq!(
                WindowOccupancy::from_state(Some(kind), false, false, false, false, true),
                WindowOccupancy::Failed
            );
        }
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::Media,
                None,
                &[
                    WindowOccupancy::Video,
                    WindowOccupancy::from_state(
                        Some(Kind::Video),
                        false,
                        false,
                        false,
                        false,
                        false,
                    ),
                ],
            ),
            OpenRouteDecision::OpenNewWindow
        );
    }

    #[test]
    fn classify_open_paths_distinguishes_media_subtitles_plugins_and_mixed() {
        assert_eq!(classify_open_paths(&[]), OpenBatchTarget::Empty);
        assert_eq!(
            classify_open_paths(&[PathBuf::from("")]),
            OpenBatchTarget::Empty
        );
        assert_eq!(
            classify_open_paths(&[PathBuf::from("/tmp/demo.irisplugin")]),
            OpenBatchTarget::PluginPackageOnly
        );
        assert_eq!(
            classify_open_paths(&[PathBuf::from("/tmp/a.srt"), PathBuf::from("/tmp/b.ASS")]),
            OpenBatchTarget::SubtitlesOnly
        );
        // Mixed video + subtitle routes as Media so the new window carries the subtitle.
        assert_eq!(
            classify_open_paths(&[
                PathBuf::from("/tmp/movie.mp4"),
                PathBuf::from("/tmp/movie.srt")
            ]),
            OpenBatchTarget::Media
        );
        assert_eq!(
            classify_open_paths(&[PathBuf::from("/tmp/photo.png")]),
            OpenBatchTarget::Media
        );
        assert_eq!(
            classify_open_paths(&[PathBuf::from("/tmp/movies_folder")]),
            OpenBatchTarget::Media
        );
    }

    #[test]
    fn external_open_opens_new_window_when_watching_video_or_audio_playing() {
        // Core user requirement: watching a video + opening image/video externally -> new window.
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::Media,
                None,
                &[WindowOccupancy::Video],
            ),
            OpenRouteDecision::OpenNewWindow
        );
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::Media,
                None,
                &[WindowOccupancy::AudioPlaying],
            ),
            OpenRouteDecision::OpenNewWindow
        );
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::Media,
                None,
                &[WindowOccupancy::Loading],
            ),
            OpenRouteDecision::OpenNewWindow
        );

        // Focused Video + background Photo -> still opens new window (does not clobber Photo).
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::Media,
                None,
                &[WindowOccupancy::Video, WindowOccupancy::Photo],
            ),
            OpenRouteDecision::OpenNewWindow
        );

        // Focused Video + background Idle -> reuses the empty Idle window.
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::Media,
                None,
                &[WindowOccupancy::Video, WindowOccupancy::Idle],
            ),
            OpenRouteDecision::ReuseWindow(1)
        );

        // Focused Photo -> protected: photo opens cascade into a new window (#321).
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::Media,
                None,
                &[WindowOccupancy::Photo],
            ),
            OpenRouteDecision::OpenNewWindow
        );
        // Focused AudioPaused / Idle / Failed -> reuses focused window.
        for reusable in [
            WindowOccupancy::Idle,
            WindowOccupancy::Failed,
            WindowOccupancy::AudioPaused,
        ] {
            assert_eq!(
                route_open_request(
                    OpenOrigin::ExternalOs,
                    OpenBatchTarget::Media,
                    None,
                    &[reusable],
                ),
                OpenRouteDecision::ReuseWindow(0)
            );
        }

        // Zero open windows -> spawns a new window.
        assert_eq!(
            route_open_request(OpenOrigin::ExternalOs, OpenBatchTarget::Media, None, &[]),
            OpenRouteDecision::OpenNewWindow
        );
    }

    #[test]
    fn empty_batch_activates_unless_focused_window_is_protected() {
        // Double-clicking the app icon with a reusable focused window (idle, failed,
        // or paused audio) just activates it.
        for reusable in [
            WindowOccupancy::Idle,
            WindowOccupancy::Failed,
            WindowOccupancy::AudioPaused,
        ] {
            assert_eq!(
                route_open_request(
                    OpenOrigin::ExternalOs,
                    OpenBatchTarget::Empty,
                    None,
                    &[reusable],
                ),
                OpenRouteDecision::ActivateOnly
            );
        }
        // While the focused window is busy, double-clicking the app icon opens a
        // fresh empty window to browse from (#321).
        for protected in [
            WindowOccupancy::Video,
            WindowOccupancy::AudioPlaying,
            WindowOccupancy::Photo,
        ] {
            assert_eq!(
                route_open_request(
                    OpenOrigin::ExternalOs,
                    OpenBatchTarget::Empty,
                    None,
                    &[protected],
                ),
                OpenRouteDecision::OpenNewWindow
            );
        }
        // Zero open windows cannot happen through forwarding (the launcher becomes
        // the primary instance), but the policy still activates.
        assert_eq!(
            route_open_request(OpenOrigin::ExternalOs, OpenBatchTarget::Empty, None, &[]),
            OpenRouteDecision::ActivateOnly
        );
        // Non-external origins keep plain activation.
        assert_eq!(
            route_open_request(
                OpenOrigin::InAppExplicit,
                OpenBatchTarget::Empty,
                Some(0),
                &[WindowOccupancy::Video],
            ),
            OpenRouteDecision::ActivateOnly
        );
    }

    #[test]
    fn in_app_explicit_and_drop_respect_current_window_protection() {
        for origin in [OpenOrigin::InAppExplicit, OpenOrigin::DropOnWindow] {
            // Current window protected -> open new window (never hijacks another idle window).
            assert_eq!(
                route_open_request(
                    origin,
                    OpenBatchTarget::Media,
                    Some(0),
                    &[WindowOccupancy::Video, WindowOccupancy::Idle],
                ),
                OpenRouteDecision::OpenNewWindow
            );
            assert_eq!(
                route_open_request(
                    origin,
                    OpenBatchTarget::Media,
                    Some(1),
                    &[WindowOccupancy::Idle, WindowOccupancy::AudioPlaying],
                ),
                OpenRouteDecision::OpenNewWindow
            );

            // Current window showing a photo -> protected: open a new window (#321).
            assert_eq!(
                route_open_request(
                    origin,
                    OpenBatchTarget::Media,
                    Some(0),
                    &[WindowOccupancy::Photo],
                ),
                OpenRouteDecision::OpenNewWindow
            );

            // Current window reusable -> use current window in-place.
            for occ in [
                WindowOccupancy::Idle,
                WindowOccupancy::Failed,
                WindowOccupancy::AudioPaused,
            ] {
                assert_eq!(
                    route_open_request(origin, OpenBatchTarget::Media, Some(0), &[occ]),
                    OpenRouteDecision::UseCurrentWindow
                );
            }
        }
    }

    #[test]
    fn in_window_nav_always_replaces_and_force_new_window_always_spawns() {
        assert_eq!(
            route_open_request(
                OpenOrigin::InWindowNav,
                OpenBatchTarget::Media,
                Some(0),
                &[WindowOccupancy::Video],
            ),
            OpenRouteDecision::UseCurrentWindow
        );
        assert_eq!(
            route_open_request(
                OpenOrigin::ForceNewWindow,
                OpenBatchTarget::Media,
                Some(0),
                &[WindowOccupancy::Idle],
            ),
            OpenRouteDecision::OpenNewWindow
        );
        assert_eq!(
            route_open_request(
                OpenOrigin::ForceNewWindow,
                OpenBatchTarget::Media,
                Some(0),
                &[WindowOccupancy::Photo],
            ),
            OpenRouteDecision::OpenNewWindow
        );
    }

    #[test]
    fn standalone_subtitles_and_plugin_packages_stay_targeted() {
        // Dropping subtitle onto playing video attaches to dropped-on window (index 1).
        assert_eq!(
            route_open_request(
                OpenOrigin::DropOnWindow,
                OpenBatchTarget::SubtitlesOnly,
                Some(1),
                &[WindowOccupancy::Idle, WindowOccupancy::Video],
            ),
            OpenRouteDecision::AttachSubtitles(1)
        );
        // External subtitle open prefers the MRU video/audio window.
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::SubtitlesOnly,
                None,
                &[WindowOccupancy::Photo, WindowOccupancy::Video],
            ),
            OpenRouteDecision::AttachSubtitles(1)
        );
        // Dropping `.irisplugin` onto a playing video opens review modal in that window.
        assert_eq!(
            route_open_request(
                OpenOrigin::DropOnWindow,
                OpenBatchTarget::PluginPackageOnly,
                Some(0),
                &[WindowOccupancy::Video],
            ),
            OpenRouteDecision::ReviewPluginPackage(0)
        );
        // External `.irisplugin` opens review modal in focused/MRU window.
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::PluginPackageOnly,
                None,
                &[WindowOccupancy::Video],
            ),
            OpenRouteDecision::ReviewPluginPackage(0)
        );
        // Empty batch activates only — unless the focused window is busy (#321).
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::Empty,
                None,
                &[WindowOccupancy::Idle],
            ),
            OpenRouteDecision::ActivateOnly
        );
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::Empty,
                None,
                &[WindowOccupancy::Video],
            ),
            OpenRouteDecision::OpenNewWindow
        );
    }
}
