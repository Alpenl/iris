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
    /// A document is open in the native viewer.
    Document,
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
    /// a displayed still photo or document, or an
    /// in-flight media load. Idle, failed error cards, and paused audio windows
    /// remain reusable on external/explicit opens.
    pub const fn is_protected(self) -> bool {
        matches!(
            self,
            Self::Video | Self::AudioPlaying | Self::Photo | Self::Document | Self::Loading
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
        .is_some_and(|e| e.eq_ignore_ascii_case("irisplugin"))
}

/// Classifies an incoming list of local file/folder paths for multi-window routing.
pub fn classify_open_paths(paths: &[PathBuf]) -> OpenBatchTarget {
    let mut paths = paths
        .iter()
        .map(PathBuf::as_path)
        .filter(|path| !path.as_os_str().is_empty());
    let Some(first) = paths.next() else {
        return OpenBatchTarget::Empty;
    };
    if is_plugin_package_path(first) && paths.all(is_plugin_package_path) {
        OpenBatchTarget::PluginPackageOnly
    } else if library::is_subtitle(first) && paths.all(library::is_subtitle) {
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
/// - `occupancies_mru`: open windows ordered from most-recently-focused (`0`) to least-recently-focused
/// - `single_window`: when `true`, external/explicit media opens reuse the current or MRU
///   window instead of spawning a second window (while `DropOnWindow` always opens in the
///   target window, and `ForceNewWindow` still opens a new window).
pub fn route_open_request(
    origin: OpenOrigin,
    target: OpenBatchTarget,
    current_index: Option<usize>,
    occupancies_mru: &[WindowOccupancy],
    single_window: bool,
) -> OpenRouteDecision {
    let valid_current = current_index.filter(|&ix| ix < occupancies_mru.len());

    match target {
        OpenBatchTarget::Empty => match origin {
            OpenOrigin::ExternalOs
                if !single_window
                    && occupancies_mru
                        .first()
                        .is_some_and(|occ| occ.is_protected()) =>
            {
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

            OpenOrigin::InWindowNav | OpenOrigin::DropOnWindow => {
                if valid_current.is_some() {
                    OpenRouteDecision::UseCurrentWindow
                } else if !occupancies_mru.is_empty() {
                    OpenRouteDecision::ReuseWindow(0)
                } else {
                    OpenRouteDecision::OpenNewWindow
                }
            }

            OpenOrigin::InAppExplicit => {
                if single_window {
                    if valid_current.is_some() {
                        OpenRouteDecision::UseCurrentWindow
                    } else if !occupancies_mru.is_empty() {
                        OpenRouteDecision::ReuseWindow(0)
                    } else {
                        OpenRouteDecision::OpenNewWindow
                    }
                } else {
                    match valid_current {
                        Some(ix) if !occupancies_mru[ix].is_protected() => {
                            OpenRouteDecision::UseCurrentWindow
                        }
                        _ => OpenRouteDecision::OpenNewWindow,
                    }
                }
            }

            OpenOrigin::ExternalOs => {
                let Some(&mru) = occupancies_mru.first() else {
                    return OpenRouteDecision::OpenNewWindow;
                };
                // Single-window mode always replaces media in the focused/MRU window (#336).
                if single_window || !mru.is_protected() {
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

/// Returns whether dropping media onto an existing window with `occupancy` will open a
/// new window instead of replacing that window's current media.
///
/// Derived directly from [`route_open_request`] so drag-drop overlays always stay in sync
/// with the routing policy.
pub fn drop_media_opens_new_window(occupancy: WindowOccupancy, single_window: bool) -> bool {
    matches!(
        route_open_request(
            OpenOrigin::DropOnWindow,
            OpenBatchTarget::Media,
            Some(0),
            &[occupancy],
            single_window,
        ),
        OpenRouteDecision::OpenNewWindow
    )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use iris_core::library::Kind;

    use super::{
        OpenBatchTarget, OpenOrigin, OpenRouteDecision, WindowOccupancy, classify_open_paths,
        drop_media_opens_new_window, route_open_request,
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

        // Still photos are protected (cascade into a new window); paused/ended audio stays reusable.
        assert_eq!(
            WindowOccupancy::from_state(Some(Kind::Photo), true, true, false, false, false),
            WindowOccupancy::Photo
        );
        assert!(WindowOccupancy::Photo.is_protected());
        assert!(WindowOccupancy::Document.is_protected());
        assert!(!WindowOccupancy::Document.is_background_reusable());
        assert!(!WindowOccupancy::Document.prefers_subtitles());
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
                false,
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
        let packages = ["", "a.IRISPLUGIN", "", "b.irisplugin"].map(PathBuf::from);
        assert_eq!(
            classify_open_paths(&packages),
            OpenBatchTarget::PluginPackageOnly
        );
        let mixed = ["a.irisplugin", "", "b.srt"].map(PathBuf::from);
        assert_eq!(classify_open_paths(&mixed), OpenBatchTarget::Media);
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
                false,
            ),
            OpenRouteDecision::OpenNewWindow
        );
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::Media,
                None,
                &[WindowOccupancy::AudioPlaying],
                false,
            ),
            OpenRouteDecision::OpenNewWindow
        );
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::Media,
                None,
                &[WindowOccupancy::Loading],
                false,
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
                false,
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
                false,
            ),
            OpenRouteDecision::ReuseWindow(1)
        );

        // Focused Photo -> protected: photo opens cascade into a new window (#327).
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::Media,
                None,
                &[WindowOccupancy::Photo],
                false,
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
                    false,
                ),
                OpenRouteDecision::ReuseWindow(0)
            );
        }

        // Zero open windows -> spawns a new window.
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::Media,
                None,
                &[],
                false,
            ),
            OpenRouteDecision::OpenNewWindow
        );
    }

    #[test]
    fn in_app_explicit_respects_current_window_protection() {
        // Current window protected -> open new window (never hijacks another idle window).
        assert_eq!(
            route_open_request(
                OpenOrigin::InAppExplicit,
                OpenBatchTarget::Media,
                Some(0),
                &[WindowOccupancy::Video, WindowOccupancy::Idle],
                false,
            ),
            OpenRouteDecision::OpenNewWindow
        );
        assert_eq!(
            route_open_request(
                OpenOrigin::InAppExplicit,
                OpenBatchTarget::Media,
                Some(1),
                &[WindowOccupancy::Idle, WindowOccupancy::AudioPlaying],
                false,
            ),
            OpenRouteDecision::OpenNewWindow
        );

        // Current window showing a photo -> protected: open a new window (#327).
        assert_eq!(
            route_open_request(
                OpenOrigin::InAppExplicit,
                OpenBatchTarget::Media,
                Some(0),
                &[WindowOccupancy::Photo],
                false,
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
                route_open_request(
                    OpenOrigin::InAppExplicit,
                    OpenBatchTarget::Media,
                    Some(0),
                    &[occ],
                    false,
                ),
                OpenRouteDecision::UseCurrentWindow
            );
        }
    }

    #[test]
    fn drop_on_window_always_replaces_target_window_regardless_of_single_window() {
        let all_occupancies = [
            WindowOccupancy::Idle,
            WindowOccupancy::Failed,
            WindowOccupancy::Photo,
            WindowOccupancy::Document,
            WindowOccupancy::AudioPaused,
            WindowOccupancy::AudioPlaying,
            WindowOccupancy::Video,
            WindowOccupancy::Loading,
        ];
        for single_window in [false, true] {
            for occ in all_occupancies {
                // Dropping onto an existing window always replaces that window (#369).
                assert_eq!(
                    route_open_request(
                        OpenOrigin::DropOnWindow,
                        OpenBatchTarget::Media,
                        Some(0),
                        &[occ, WindowOccupancy::Idle],
                        single_window,
                    ),
                    OpenRouteDecision::UseCurrentWindow
                );
                assert_eq!(
                    route_open_request(
                        OpenOrigin::DropOnWindow,
                        OpenBatchTarget::Media,
                        Some(1),
                        &[WindowOccupancy::Idle, occ],
                        single_window,
                    ),
                    OpenRouteDecision::UseCurrentWindow
                );
                // Overlay helper stays strictly synchronized with `route_open_request`.
                assert!(!drop_media_opens_new_window(occ, single_window));
            }

            // Missing current index falls back to ReuseWindow(0) if any window exists, else OpenNewWindow.
            assert_eq!(
                route_open_request(
                    OpenOrigin::DropOnWindow,
                    OpenBatchTarget::Media,
                    None,
                    &[WindowOccupancy::Video],
                    single_window,
                ),
                OpenRouteDecision::ReuseWindow(0)
            );
            assert_eq!(
                route_open_request(
                    OpenOrigin::DropOnWindow,
                    OpenBatchTarget::Media,
                    None,
                    &[],
                    single_window,
                ),
                OpenRouteDecision::OpenNewWindow
            );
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
                false,
            ),
            OpenRouteDecision::UseCurrentWindow
        );
        assert_eq!(
            route_open_request(
                OpenOrigin::ForceNewWindow,
                OpenBatchTarget::Media,
                Some(0),
                &[WindowOccupancy::Idle],
                false,
            ),
            OpenRouteDecision::OpenNewWindow
        );
        assert_eq!(
            route_open_request(
                OpenOrigin::ForceNewWindow,
                OpenBatchTarget::Media,
                Some(0),
                &[WindowOccupancy::Photo],
                false,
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
                false,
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
                false,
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
                false,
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
                false,
            ),
            OpenRouteDecision::ReviewPluginPackage(0)
        );
        // External empty launch (e.g. Windows desktop/Start Menu shortcut double-click)
        // opens a fresh empty window (or focuses an existing idle background window) when
        // the focused window is protected, and otherwise activates the reusable window (#326).
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::Empty,
                None,
                &[WindowOccupancy::Video],
                false,
            ),
            OpenRouteDecision::OpenNewWindow
        );
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::Empty,
                None,
                &[WindowOccupancy::AudioPlaying],
                false,
            ),
            OpenRouteDecision::OpenNewWindow
        );
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::Empty,
                None,
                &[WindowOccupancy::Video, WindowOccupancy::Idle],
                false,
            ),
            OpenRouteDecision::ReuseWindow(1)
        );
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::Empty,
                None,
                &[WindowOccupancy::Photo],
                false,
            ),
            OpenRouteDecision::OpenNewWindow
        );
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
                    false,
                ),
                OpenRouteDecision::ActivateOnly
            );
        }
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::Empty,
                None,
                &[],
                false,
            ),
            OpenRouteDecision::ActivateOnly
        );
        assert_eq!(
            route_open_request(
                OpenOrigin::InAppExplicit,
                OpenBatchTarget::Empty,
                Some(0),
                &[WindowOccupancy::Video],
                false,
            ),
            OpenRouteDecision::ActivateOnly
        );
    }

    #[test]
    fn single_window_mode_reuses_current_or_mru_window_while_honoring_force_new_window() {
        for occ in [
            WindowOccupancy::Video,
            WindowOccupancy::AudioPlaying,
            WindowOccupancy::Photo,
            WindowOccupancy::Document,
            WindowOccupancy::Loading,
        ] {
            assert_eq!(
                route_open_request(
                    OpenOrigin::ExternalOs,
                    OpenBatchTarget::Media,
                    None,
                    &[occ, WindowOccupancy::Idle],
                    true,
                ),
                OpenRouteDecision::ReuseWindow(0)
            );
            for origin in [OpenOrigin::InAppExplicit, OpenOrigin::DropOnWindow] {
                assert_eq!(
                    route_open_request(
                        origin,
                        OpenBatchTarget::Media,
                        Some(0),
                        &[occ, WindowOccupancy::Idle],
                        true,
                    ),
                    OpenRouteDecision::UseCurrentWindow
                );
            }
            assert_eq!(
                route_open_request(
                    OpenOrigin::ExternalOs,
                    OpenBatchTarget::Empty,
                    None,
                    &[occ],
                    true,
                ),
                OpenRouteDecision::ActivateOnly
            );
        }

        // Zero open windows still opens a window, and explicit ForceNewWindow is preserved.
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::Media,
                None,
                &[],
                true,
            ),
            OpenRouteDecision::OpenNewWindow
        );
        assert_eq!(
            route_open_request(
                OpenOrigin::ForceNewWindow,
                OpenBatchTarget::Media,
                Some(0),
                &[WindowOccupancy::Video],
                true,
            ),
            OpenRouteDecision::OpenNewWindow
        );
        // Subtitles and plugin packages retain their targeted routing.
        assert_eq!(
            route_open_request(
                OpenOrigin::DropOnWindow,
                OpenBatchTarget::SubtitlesOnly,
                Some(1),
                &[WindowOccupancy::Idle, WindowOccupancy::Video],
                true,
            ),
            OpenRouteDecision::AttachSubtitles(1)
        );
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::PluginPackageOnly,
                None,
                &[WindowOccupancy::Video],
                true,
            ),
            OpenRouteDecision::ReviewPluginPackage(0)
        );
    }
}
