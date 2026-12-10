//! Narrow `IRIS_CONTROL` diagnostic snapshot and debug-command forwarding APIs
//! on [`super::AppModel`], gated strictly behind `#[cfg(any(debug_assertions, feature = "devtools"))]`.

#[cfg(any(debug_assertions, feature = "devtools"))]
use std::path::PathBuf;

#[cfg(any(debug_assertions, feature = "devtools"))]
use iris_api::v2::{ErrorCode, Id};
#[cfg(any(debug_assertions, feature = "devtools"))]
use iris_core::catalog::{MediaFilter, SidebarMode};
#[cfg(any(debug_assertions, feature = "devtools"))]
use iris_core::keymap::KeymapScheme;
#[cfg(any(debug_assertions, feature = "devtools"))]
use iris_core::player::{AspectMode, Session};
#[cfg(any(debug_assertions, feature = "devtools"))]
use iris_core::settings::{ChromeStylePreference, OnEof, ResolvedChromeStyle, Side};
#[cfg(any(debug_assertions, feature = "devtools"))]
use iris_plugin_host::PluginInfo;

#[cfg(any(debug_assertions, feature = "devtools"))]
use super::AppModel;
#[cfg(any(debug_assertions, feature = "devtools"))]
use crate::playback::SessionPort;
#[cfg(any(debug_assertions, feature = "devtools"))]
use crate::plugins::PluginBatchOutcome;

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
    pub sidebar_tabs: Vec<SidebarMode>,
    pub rows_len: usize,
    pub queue_len: usize,
    pub keymap_scheme: KeymapScheme,
    pub theme_id: &'a str,
    pub chrome_style_pref: ChromeStylePreference,
    pub effective_chrome_style: ResolvedChromeStyle,
    pub modal_open: bool,
    pub consent_open: bool,
    pub active_plugin_theme_loaded: bool,
    pub installed_plugins: Vec<String>,
    pub sources_len: usize,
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
            always_on_top: s.always_on_top,
            photo_filmstrip: s.photo_filmstrip,
            directory_open: s.directory_open,
            sidebar_mode: self.catalog.sidebar_mode(),
            sidebar_tabs: vec![SidebarMode::Playlist, SidebarMode::Browse],
            rows_len: self.catalog.rows().len(),
            queue_len: self.catalog.queue().len(),
            keymap_scheme: self.workbench.keymap.scheme,
            theme_id: &s.theme_id,
            chrome_style_pref: s.chrome_style,
            effective_chrome_style: self.effective_chrome_style(),
            modal_open: self.plugins.active_modal().is_some(),
            consent_open: self.plugins.has_host_consent(),
            active_plugin_theme_loaded: self.plugins.active_theme().is_some(),
            installed_plugins: sorted_installed_plugin_ids(self.plugins.list()),
            sources_len: self.plugins.media_sources().len(),
        }
    }

    /// Submits a local plugin development directory (or `.irisplugin` archive) for
    /// standard Host Permission Review.
    pub fn debug_dev_review_path(
        &mut self,
        path: PathBuf,
    ) -> (Result<Id, ErrorCode>, PluginBatchOutcome) {
        let mut out = PluginBatchOutcome::default();
        let res = self.plugins.window().dev_review_path(path);
        match res {
            Ok(_) => out.push_toast(
                self.active_locale
                    .pick("正在验证本地开发插件…", "Verifying local dev plugin…"),
                false,
            ),
            Err(error) => {
                log::warn!("dev plugin review rejected: {error:?}");
                let prefix = self
                    .active_locale
                    .pick("无法审核开发插件", "Cannot review dev plugin");
                out.push_toast(
                    format!(
                        "{prefix} · {}",
                        crate::i18n::error_code_label(self.active_locale, error)
                    ),
                    true,
                );
            }
        }
        self.reconcile_plugin_outcome(&mut out);
        (res, out)
    }

    /// Triggers a dev-only hot-reload for `plugin_id` from `path` (or its
    /// remembered in-memory dev source path when `path` is `None`).
    pub fn debug_dev_reload_plugin(
        &mut self,
        plugin_id: &str,
        path: Option<PathBuf>,
    ) -> (Result<(), ErrorCode>, PluginBatchOutcome) {
        let mut out = PluginBatchOutcome::default();
        let res = self.plugins.window().dev_reload(plugin_id, path);
        match res {
            Ok(()) => {
                let msg = match self.active_locale {
                    iris_core::locale::UiLocale::ZhHans => format!("正在热重载 {plugin_id}…"),
                    iris_core::locale::UiLocale::En => format!("Hot-reloading {plugin_id}…"),
                };
                out.push_toast(msg, false);
            }
            Err(error) => {
                log::warn!("dev plugin reload rejected for {plugin_id}: {error:?}");
                let err_label = crate::i18n::error_code_label(self.active_locale, error);
                let msg = match self.active_locale {
                    iris_core::locale::UiLocale::ZhHans => {
                        format!("无法热重载 {plugin_id} · {err_label}")
                    }
                    iris_core::locale::UiLocale::En => {
                        format!("Cannot hot-reload {plugin_id} · {err_label}")
                    }
                };
                out.push_toast(msg, true);
            }
        }
        self.reconcile_plugin_outcome(&mut out);
        (res, out)
    }

    /// Returns the in-memory local dev source path currently associated with `plugin_id`.
    pub fn debug_dev_source_path(&self, plugin_id: &str) -> Option<PathBuf> {
        self.plugins.window().dev_source_path(plugin_id)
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
    use iris_plugin_host::{Installed, PluginHost, PluginInfo, PluginStatus};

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

        fn execute(&mut self, _command: Command) -> Result<()> {
            Ok(())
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
                installed: Some(fake_installed("z.theme")),
                manifest: None,
                binding: None,
                sources: None,
            },
            PluginInfo {
                id: "broken.record".into(),
                enabled: true,
                status: PluginStatus::Failed(iris_api::v2::ErrorCode::InvalidArgument),
                installed: None,
                manifest: None,
                binding: None,
                sources: None,
            },
            PluginInfo {
                id: "a.theme".into(),
                enabled: false,
                status: PluginStatus::Disabled,
                installed: Some(fake_installed("a.theme")),
                manifest: None,
                binding: None,
                sources: None,
            },
            PluginInfo {
                id: "z.theme".into(),
                enabled: true,
                status: PluginStatus::Ready,
                installed: Some(fake_installed("z.theme")),
                manifest: None,
                binding: None,
                sources: None,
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
            r##"{
  "id": "example.debug-theme",
  "name": "Debug Theme",
  "version": "0.0.15",
  "protocol": 2,
  "abi": 2,
  "api_version": "0.0.1",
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
}"##,
        )
        .expect("write dev theme manifest");

        let now = Instant::now();
        let startup =
            StartupWorkbench::from_paths(dir.0.join("settings.conf"), dir.0.join("keymap.json"));
        let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false)
            .expect("open isolated plugin host");
        let (plugins, _wake) =
            PluginController::open_window(host, &[], "graphite", Vec::new(), now);
        let catalog = CatalogController::with_stores(
            LocationStore::load_from(&dir.0.join("locations.json")),
            Store::load_from_dir(&store_dir),
            SidebarMode::Browse,
            SortBy::Name,
            SortOrder::Asc,
            now,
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

        let (review_res, _) = app.debug_dev_review_path(dev_dir.clone());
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
}
