//! Narrow `IRIS_CONTROL` diagnostic snapshot and debug-command forwarding APIs
//! on [`super::AppModel`], gated strictly behind `#[cfg(any(debug_assertions, feature = "devtools"))]`.

#[cfg(any(debug_assertions, feature = "devtools"))]
use iris_core::catalog::{MediaFilter, SidebarMode};
#[cfg(any(debug_assertions, feature = "devtools"))]
use iris_core::keymap::KeymapScheme;
#[cfg(any(debug_assertions, feature = "devtools"))]
use iris_core::player::{AspectMode, Session};
#[cfg(any(debug_assertions, feature = "devtools"))]
use iris_core::settings::{DockStyle, OnEof, Side, WindowFrame};
#[cfg(any(debug_assertions, feature = "devtools"))]
use iris_plugin_host::PluginInfo;
#[cfg(any(debug_assertions, feature = "devtools"))]
use serde::Serialize;

#[cfg(any(debug_assertions, feature = "devtools"))]
use super::AppModel;
#[cfg(any(debug_assertions, feature = "devtools"))]
use crate::playback::SessionPort;

/// Parses a `filter <arg>` `IRIS_CONTROL` command token into a [`MediaFilter`].
#[cfg(any(debug_assertions, feature = "devtools"))]
pub fn parse_debug_filter(arg: &str) -> MediaFilter {
    match arg {
        "video" => MediaFilter::Video,
        "photo" => MediaFilter::Photo,
        "audio" => MediaFilter::Audio,
        "favorites" => MediaFilter::FavoritesOnly,
        _ => MediaFilter::All,
    }
}

/// Read-only headless diagnostic snapshot for `[iris/control] state ...`.
#[cfg(any(debug_assertions, feature = "devtools"))]
#[derive(Clone, Debug, PartialEq)]
pub struct DebugStateSnapshot<'a> {
    pub time_pos: f64,
    pub duration: f64,
    pub paused: bool,
    pub volume: f64,
    pub muted: bool,
    pub speed: f64,
    pub loop_file: bool,
    pub on_eof: OnEof,
    pub aspect: AspectMode,
    pub sub_delay: f64,
    pub video_size: (i64, i64),
    pub hwdec: &'a str,
    pub directory_open: bool,
    pub directory_width: f32,
    pub directory_side: Side,
    pub filter: MediaFilter,
    pub favorite: bool,
}

/// Read-only headless diagnostic snapshot for `[iris/control] ui` and `ui_json`.
#[cfg(any(debug_assertions, feature = "devtools"))]
#[derive(Clone, Debug, PartialEq)]
pub struct DebugUiSnapshot<'a> {
    pub seek_step: f64,
    pub always_on_top: bool,
    pub photo_filmstrip: bool,
    pub directory_open: bool,
    pub sidebar_mode: SidebarMode,
    pub rows_len: usize,
    pub queue_len: usize,
    pub keymap_scheme: KeymapScheme,
    pub theme_id: &'a str,
    pub window_frame: WindowFrame,
    pub dock_style: DockStyle,
    pub modal_open: bool,
    pub consent_open: bool,
    pub active_plugin_theme_loaded: bool,
    pub installed_plugins: Vec<String>,
    pub sources_len: usize,
}

/// Finite rectangle serialized in `IRIS_CONTROL` JSON diagnostics.
#[cfg(any(debug_assertions, feature = "devtools"))]
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct DebugRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[cfg(any(debug_assertions, feature = "devtools"))]
impl DebugRect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Option<Self> {
        [x, y, w, h]
            .into_iter()
            .all(f32::is_finite)
            .then_some(Self { x, y, w, h })
    }
}

#[cfg(any(debug_assertions, feature = "devtools"))]
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct DebugWindowSize {
    pub w: f32,
    pub h: f32,
}

#[cfg(any(debug_assertions, feature = "devtools"))]
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct DebugShellJson {
    pub frameless: bool,
    pub titlebar_mode: &'static str,
    pub titlebar_visible: bool,
    pub hide_dividers: bool,
    pub viewport_drag_window: bool,
    pub fit_window_to_video: bool,
    pub effective_sidebar_width: f32,
    pub floating_dock_max_width: Option<f32>,
    pub dock_margin: Option<f32>,
}

#[cfg(any(debug_assertions, feature = "devtools"))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DebugColorsJson {
    pub window_bg: String,
    pub dock_bg: String,
    pub text: String,
    pub text_muted: String,
    pub text_dim: String,
    pub text_faint: String,
    pub accent: String,
    pub accent_text: String,
    pub danger: String,
    pub line: String,
    pub line_strong: String,
}

#[cfg(any(debug_assertions, feature = "devtools"))]
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct DebugBoundsJson {
    pub settings: Option<DebugRect>,
    pub frame_toggle: Option<DebugRect>,
    pub presets: Option<DebugRect>,
    pub sidebar_toggle: Option<DebugRect>,
    pub dock: Option<DebugRect>,
    pub more_menu: Option<DebugRect>,
    pub plugin_overflow: Option<DebugRect>,
    pub info: Option<DebugRect>,
    pub app_menu: Option<DebugRect>,
}

#[cfg(any(debug_assertions, feature = "devtools"))]
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DebugToolbarButtonJson<'a> {
    pub plugin_id: &'a str,
    pub id: &'a str,
    pub action_id: &'a str,
    pub bounds: Option<DebugRect>,
}

#[cfg(any(debug_assertions, feature = "devtools"))]
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DebugPluginsJson<'a> {
    pub toolbar_total: usize,
    pub toolbar_visible: usize,
    pub toolbar_inline: bool,
    pub toolbar_buttons: Vec<DebugToolbarButtonJson<'a>>,
    pub toolbar_overflow_buttons: Vec<DebugToolbarButtonJson<'a>>,
    pub status_total: usize,
    pub status_visible: usize,
    pub status_buttons: Vec<DebugToolbarButtonJson<'a>>,
    pub overlay_nodes: usize,
    pub timed_cues: usize,
}

#[cfg(any(debug_assertions, feature = "devtools"))]
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct DebugSizesJson {
    pub text_xs: f32,
    pub text_sm: f32,
    pub text_md: f32,
    pub text_lg: f32,
    pub icon_sm: f32,
    pub icon_md: f32,
    pub icon_lg: f32,
    pub control_h_sm: f32,
    pub control_h_md: f32,
    pub row_h: f32,
    pub dock_h: f32,
    pub titlebar_h: f32,
}

/// Typed `IRIS_CONTROL` `ui_json` payload serialized directly via `serde_json`.
#[cfg(any(debug_assertions, feature = "devtools"))]
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DebugUiJson<'a> {
    pub theme_id: &'a str,
    pub active_plugin_theme_loaded: bool,
    pub window_frame: &'static str,
    pub dock_style: &'static str,
    pub directory_open: bool,
    pub dock_visible: bool,
    pub chrome_visible: bool,
    pub consent_open: bool,
    pub installed_plugins: &'a [String],
    pub renders: u64,
    pub window: DebugWindowSize,
    pub shell: DebugShellJson,
    pub colors: DebugColorsJson,
    pub bounds: DebugBoundsJson,
    pub plugins: DebugPluginsJson<'a>,
    pub ui_size: &'static str,
    pub layout_scale: f32,
    pub sizes: DebugSizesJson,
}

#[cfg(any(debug_assertions, feature = "devtools"))]
impl DebugUiJson<'_> {
    pub fn to_json_string(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_owned())
    }
}

#[cfg(any(debug_assertions, feature = "devtools"))]
pub fn debug_json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned())
}

#[cfg(any(debug_assertions, feature = "devtools"))]
pub fn debug_json_rect(rect: Option<DebugRect>) -> String {
    serde_json::to_string(&rect).unwrap_or_else(|_| "null".to_owned())
}

#[cfg(any(debug_assertions, feature = "devtools"))]
fn sorted_installed_plugin_ids(plugins: &[PluginInfo]) -> Vec<String> {
    let mut ids: Vec<String> = plugins
        .iter()
        .filter(|p| p.installed.is_some() || p.binding.as_ref().is_some_and(|b| b.is_live()))
        .map(|p| p.id.clone())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

#[cfg(any(debug_assertions, feature = "devtools"))]
impl<S: SessionPort> AppModel<S> {
    /// Applies a `filter <arg>` debug command to the catalog.
    pub fn debug_apply_filter(&mut self, arg: &str) -> MediaFilter {
        let filter = parse_debug_filter(arg);
        self.set_filter(filter);
        self.catalog.filter()
    }

    /// Captures the headless domain fields formatted by `[iris/control] state`.
    pub fn debug_state_snapshot(&self) -> DebugStateSnapshot<'_> {
        let session = self.playback.session();
        let st = session.state();
        let favorite = session
            .current_media_uri()
            .is_some_and(|u| self.catalog.store().is_favorite(&u));
        let s = &self.workbench.settings;
        DebugStateSnapshot {
            time_pos: st.time_pos,
            duration: st.duration,
            paused: st.paused,
            volume: st.volume,
            muted: st.muted,
            speed: st.speed,
            loop_file: st.loop_file,
            on_eof: self.effective_playback_mode(),
            aspect: st.aspect,
            sub_delay: st.sub_delay,
            video_size: st.video_size,
            hwdec: &st.hwdec,
            directory_open: s.directory_open,
            directory_width: s.directory_width,
            directory_side: s.directory_side,
            filter: self.catalog.filter(),
            favorite,
        }
    }

    /// Captures the headless domain fields formatted by `[iris/control] ui` and `ui_json`.
    pub fn debug_ui_snapshot(&self) -> DebugUiSnapshot<'_> {
        let s = &self.workbench.settings;
        DebugUiSnapshot {
            seek_step: s.seek_step,
            always_on_top: s.always_on_top_mode.should_pin(false),
            photo_filmstrip: s.photo_filmstrip,
            directory_open: s.directory_open,
            sidebar_mode: self.catalog.sidebar_mode(),
            rows_len: self.catalog.rows().len(),
            queue_len: self.catalog.queue().len(),
            keymap_scheme: self.workbench.keymap.scheme,
            theme_id: &s.theme_id,
            window_frame: s.window_frame,
            dock_style: s.dock_style,
            modal_open: self.plugins.active_modal().is_some(),
            consent_open: self.plugins.has_host_consent(),
            active_plugin_theme_loaded: self.plugins.active_theme().is_some(),
            installed_plugins: sorted_installed_plugin_ids(self.plugins.list()),
            sources_len: self.plugins.media_sources().len(),
        }
    }
}

#[cfg(any(debug_assertions, feature = "devtools"))]
impl AppModel<Session> {
    pub fn debug_mpv_property(&self, name: &str) -> Result<String, anyhow::Error> {
        self.playback.session().debug_property(name)
    }

    pub fn debug_mpv_command(&self, args: &[&str]) -> Result<(), anyhow::Error> {
        self.playback.session().debug_command(args)
    }
}

#[cfg(all(test, any(debug_assertions, feature = "devtools")))]
mod tests {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use anyhow::Result;
    use iris_core::bookmarks::LocationStore;
    use iris_core::catalog::SidebarMode;
    use iris_core::library::{SortBy, SortOrder};
    use iris_core::media_uri::MediaUri;
    use iris_core::player::{Command, PlaybackState};
    use iris_core::store::Store;
    use iris_core::vault::CredentialVault;
    use iris_plugin_host::{Installed, PluginHost, PluginInfo, PluginStatus, RuntimeState};

    use super::{AppModel, sorted_installed_plugin_ids};
    use crate::catalog::CatalogController;
    use crate::playback::{PlaybackOrchestrator, SessionPort};
    use crate::plugins::PluginController;
    use crate::workbench::StartupWorkbench;

    #[derive(Default)]
    struct NoopSession {
        state: PlaybackState,
    }

    impl SessionPort for NoopSession {
        type Update = ();

        fn state(&self) -> &PlaybackState {
            &self.state
        }

        fn is_loaded(&self) -> bool {
            false
        }

        fn current(&self) -> Option<&Path> {
            None
        }

        fn current_media_uri(&self) -> Option<MediaUri> {
            None
        }

        fn current_title(&self) -> Option<&str> {
            None
        }

        fn may_share_current_identity(&self) -> bool {
            false
        }

        fn execute(&mut self, command: Command) -> Result<iris_core::player::TransportEffect> {
            Ok(command.transport_effect())
        }
    }

    fn fake_installed(plugin_id: &str) -> Installed {
        serde_json::from_value(serde_json::json!({
            "plugin_id": plugin_id,
            "installation_id": "inst-0001",
            "digest": vec![0u8; 32],
            "object": "inst-0001.irisplugin",
            "grants": [],
            "network": {},
        }))
        .expect("valid test Installed record")
    }

    #[test]
    fn sorted_installed_plugin_ids_filters_corrupt_entries_and_sorts_uniquely() {
        let infos = vec![
            PluginInfo {
                id: "z.theme".into(),
                enabled: true,
                status: PluginStatus::Ready,
                runtime_state: RuntimeState::DeclarativeApplied,
                runtime_auto_paused: false,
                installed: Some(fake_installed("z.theme")),
                manifest: None,
                workbench: None,
                binding: None,
                sources: None,
                source_summaries: Default::default(),
            },
            PluginInfo {
                id: "broken.record".into(),
                enabled: true,
                status: PluginStatus::Failed(iris_api::v2::ErrorCode::InvalidArgument),
                runtime_state: RuntimeState::SecurityBlocked {
                    code: iris_api::v2::ErrorCode::InvalidArgument,
                },
                runtime_auto_paused: false,
                installed: None,
                manifest: None,
                workbench: None,
                binding: None,
                sources: None,
                source_summaries: Default::default(),
            },
            PluginInfo {
                id: "a.theme".into(),
                enabled: false,
                status: PluginStatus::Disabled,
                runtime_state: RuntimeState::Disabled,
                runtime_auto_paused: false,
                installed: Some(fake_installed("a.theme")),
                manifest: None,
                workbench: None,
                binding: None,
                sources: None,
                source_summaries: Default::default(),
            },
            PluginInfo {
                id: "z.theme".into(),
                enabled: true,
                status: PluginStatus::Ready,
                runtime_state: RuntimeState::DeclarativeApplied,
                runtime_auto_paused: false,
                installed: Some(fake_installed("z.theme")),
                manifest: None,
                workbench: None,
                binding: None,
                sources: None,
                source_summaries: Default::default(),
            },
        ];
        assert_eq!(
            sorted_installed_plugin_ids(&infos),
            vec!["a.theme".to_owned(), "z.theme".to_owned()]
        );
    }

    #[test]
    fn debug_ui_snapshot_tracks_consent_installed_plugins_and_active_theme() {
        struct CleanupDir(std::path::PathBuf);
        impl Drop for CleanupDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let raw_dir =
            std::env::temp_dir().join(format!("iris-app-debug-snapshot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&raw_dir);
        std::fs::create_dir_all(&raw_dir).expect("create temp root");
        let dir = CleanupDir(iris_core::library::safe_resolve_path(&raw_dir));
        let dev_dir = dir.0.join("dev-theme");
        let store_dir = dir.0.join("store");
        std::fs::create_dir_all(&dev_dir).expect("create dev dir");
        std::fs::create_dir_all(&store_dir).expect("create store dir");
        std::fs::write(
            dev_dir.join("plugin.json"),
            serde_json::to_vec(&serde_json::json!({
              "id": "example.debug-theme",
              "name": "Debug Theme",
              "version": "0.0.15",
              "protocol": 2,
              "abi": 2,
              "api_version": iris_api::PLUGIN_API_VERSION,
              "entry": null,
              "permissions": ["ui_theme"],
              "theme": {
                "name": "Debug Theme",
                "mode": "dark",
                "window_bg": "#161310",
                "text": "#F4EEE5",
                "accent": "#E7AB55",
                "danger": "#F87171",
                "dock_bg": "#1E1813EB"
              }
            }))
            .unwrap(),
        )
        .expect("write dev theme manifest");

        let now = Instant::now();
        let startup =
            StartupWorkbench::from_paths(dir.0.join("settings.conf"), dir.0.join("keymap.json"));
        let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false)
            .expect("open isolated plugin host");
        let (plugins, _wake) = PluginController::open_window(host, &[], "graphite", now);
        let catalog = CatalogController::with_stores(
            LocationStore::load_from(&dir.0.join("locations.json")),
            Store::load_from_dir(&store_dir),
            SidebarMode::Browse,
            SortBy::Name,
            SortOrder::Asc,
        );
        let mut app = AppModel::from_parts(
            PlaybackOrchestrator::new(NoopSession::default(), now),
            catalog,
            plugins,
            startup.workbench,
        );

        // Selecting an uninstalled plugin theme preserves startup behavior without reporting loaded.
        app.set_theme_id("plugin:example.debug-theme")
            .expect("startup-compatible theme selection");
        let before = app.debug_ui_snapshot();
        assert_eq!(before.theme_id, "plugin:example.debug-theme");
        assert!(!before.consent_open);
        assert!(!before.active_plugin_theme_loaded);
        assert!(before.installed_plugins.is_empty());

        let (review_res, _) = app.plugin_dev_review_path(dev_dir.clone());
        review_res.expect("enqueue dev review");
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let _ = app.poll_plugins(Instant::now());
            if app.debug_ui_snapshot().consent_open {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            app.debug_ui_snapshot().consent_open,
            "consent_open must become true once review summary arrives"
        );

        let _ = app.approve_host_consent();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let _ = app.poll_plugins(Instant::now());
            let snap = app.debug_ui_snapshot();
            let ready = app.plugins().is_ready("example.debug-theme")
                && app
                    .plugins()
                    .list()
                    .iter()
                    .any(|p| p.id == "example.debug-theme" && p.status == PluginStatus::Ready);
            if !snap.consent_open
                && ready
                && snap
                    .installed_plugins
                    .iter()
                    .any(|id| id == "example.debug-theme")
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let installed = app.debug_ui_snapshot();
        assert!(
            !installed.consent_open,
            "consent_open must close after approval"
        );
        assert_eq!(
            installed.installed_plugins,
            vec!["example.debug-theme".to_owned()]
        );
        assert!(
            dir.0
                .join("plugins-v2/installed/example.debug-theme.json")
                .is_file(),
            "installed record must exist on disk"
        );

        // Selecting the now-installed, Ready plugin theme must report active_plugin_theme_loaded.
        app.set_theme_id("plugin:example.debug-theme")
            .expect("select installed plugin theme");
        let selected = app.debug_ui_snapshot();
        assert_eq!(selected.theme_id, "plugin:example.debug-theme");
        assert!(
            selected.active_plugin_theme_loaded,
            "active_plugin_theme_loaded must become true once theme plugin is Ready"
        );

        // Switching back to a built-in theme clears active_plugin_theme_loaded.
        app.set_theme_id("graphite").expect("switch to graphite");
        let builtin = app.debug_ui_snapshot();
        assert_eq!(builtin.theme_id, "graphite");
        assert!(!builtin.active_plugin_theme_loaded);

        app.plugins.shutdown();
    }

    #[test]
    fn debug_ui_json_serializes_exact_locked_contract_fields() {
        use std::collections::BTreeSet;

        use super::{
            DebugBoundsJson, DebugColorsJson, DebugPluginsJson, DebugRect, DebugShellJson,
            DebugSizesJson, DebugToolbarButtonJson, DebugUiJson, DebugWindowSize,
        };

        let installed = vec!["example.cinema-ui".to_owned()];
        let payload = DebugUiJson {
            theme_id: "example.cinema-ui",
            active_plugin_theme_loaded: true,
            window_frame: "frameless",
            dock_style: "floating",
            directory_open: false,
            dock_visible: true,
            chrome_visible: true,
            consent_open: false,
            installed_plugins: &installed,
            renders: 4,
            window: DebugWindowSize {
                w: 1440.0,
                h: 900.0,
            },
            shell: DebugShellJson {
                frameless: true,
                titlebar_mode: "overlay_hover",
                titlebar_visible: false,
                hide_dividers: true,
                viewport_drag_window: true,
                fit_window_to_video: false,
                effective_sidebar_width: 280.0,
                floating_dock_max_width: Some(760.0),
                dock_margin: Some(12.0),
            },
            colors: DebugColorsJson {
                window_bg: "#111215".into(),
                dock_bg: "#181A1F".into(),
                text: "#ECEFF4".into(),
                text_muted: "#C0C8D4".into(),
                text_dim: "#96A1B2".into(),
                text_faint: "#7A8598".into(),
                accent: "#60A5FA".into(),
                accent_text: "#0B0D10".into(),
                danger: "#F87171".into(),
                line: "#2A2F3A".into(),
                line_strong: "#3A4150".into(),
            },
            bounds: DebugBoundsJson {
                settings: DebugRect::new(1400.0, 4.0, 28.0, 28.0),
                frame_toggle: None,
                presets: None,
                sidebar_toggle: None,
                dock: None,
                more_menu: None,
                plugin_overflow: None,
                info: None,
                app_menu: None,
            },
            plugins: DebugPluginsJson {
                toolbar_total: 1,
                toolbar_visible: 1,
                toolbar_inline: true,
                toolbar_buttons: vec![DebugToolbarButtonJson {
                    plugin_id: "demo.p",
                    id: "b\"1",
                    action_id: "act\n1",
                    bounds: DebugRect::new(20.0, 32.0, 1119.9999, 28.0),
                }],
                toolbar_overflow_buttons: Vec::new(),
                status_total: 0,
                status_visible: 0,
                status_buttons: Vec::new(),
                overlay_nodes: 0,
                timed_cues: 0,
            },
            ui_size: "standard",
            layout_scale: 1.0,
            sizes: DebugSizesJson {
                text_xs: 11.0,
                text_sm: 12.0,
                text_md: 13.0,
                text_lg: 15.0,
                icon_sm: 14.0,
                icon_md: 16.0,
                icon_lg: 18.0,
                control_h_sm: 26.0,
                control_h_md: 30.0,
                row_h: 28.0,
                dock_h: 44.0,
                titlebar_h: 36.0,
            },
        };
        let encoded = payload.to_json_string();
        assert!(!encoded.contains('\n'));
        let value: serde_json::Value = serde_json::from_str(&encoded).expect("valid JSON");
        let root_keys: BTreeSet<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            root_keys,
            BTreeSet::from([
                "theme_id",
                "active_plugin_theme_loaded",
                "window_frame",
                "dock_style",
                "directory_open",
                "dock_visible",
                "chrome_visible",
                "consent_open",
                "installed_plugins",
                "renders",
                "window",
                "shell",
                "colors",
                "bounds",
                "plugins",
                "ui_size",
                "layout_scale",
                "sizes",
            ])
        );
        let shell_keys: BTreeSet<&str> = value["shell"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            shell_keys,
            BTreeSet::from([
                "frameless",
                "titlebar_mode",
                "titlebar_visible",
                "hide_dividers",
                "viewport_drag_window",
                "fit_window_to_video",
                "effective_sidebar_width",
                "floating_dock_max_width",
                "dock_margin",
            ])
        );
        let bounds_keys: BTreeSet<&str> = value["bounds"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            bounds_keys,
            BTreeSet::from([
                "settings",
                "frame_toggle",
                "presets",
                "sidebar_toggle",
                "dock",
                "more_menu",
                "plugin_overflow",
                "info",
                "app_menu",
            ])
        );
        assert_eq!(value["plugins"]["toolbar_buttons"][0]["id"], "b\"1");
        assert_eq!(
            value["plugins"]["toolbar_buttons"][0]["action_id"],
            "act\n1"
        );
        assert!(DebugRect::new(0.0, 0.0, f32::NAN, 1.0).is_none());
    }
}
