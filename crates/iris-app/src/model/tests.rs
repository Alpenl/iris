//! Headless unit and cross-layer contract tests for [`super::AppModel`],
//! multi-domain appearance/plugin/catalog/playback coordination, two-phase native
//! shutdown ordering, narrow `devtools` diagnostics, and migrated app contracts.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use anyhow::Result;
use iris_api::v2::{Capability, ErrorCode, HostCommand, Id, source::PlaylistEntry};
use iris_api::{SidebarPanel, StreamVariant, UiThemeSpec};
use iris_core::bookmarks::LocationStore;
use iris_core::catalog::{QueueItem, QueueOrder, SidebarMode};
use iris_core::library::{Kind, SortBy, SortOrder};
use iris_core::media_uri::MediaUri;
use iris_core::player::{
    Chapter, Command, ExternalTrack, MediaStats, MonitorLutFilter, PlaybackState, ScopedPlayback,
    Session, SessionEvent, Track, TrackKind,
};
use iris_core::settings::{
    DockStyle, Hwdec, OnEof, OsdAnchor, Settings, SubLang, UiSize, WindowFrame,
};
use iris_core::store::{AnnotationEdit, ColorLabel, Store};
use iris_core::vault::CredentialVault;
use iris_plugin_host::{PluginHost, PluginStatus};

use super::AppModel;
use crate::catalog::{CatalogController, StepAction};
use crate::playback::{
    EofOutcome, EqChannel, PlaybackOrchestrator, PlayerProgress, SessionPort,
    WindowShutdownCoordinator,
};
use crate::plugins::{
    ActiveStreamMeta, PluginController, PluginModalState, PluginThemeStatus,
    find_plugin_playlist_index, remote_search_query, resolve_playlist_current,
    should_record_progress, should_suppress_playback_error_toast,
};
use crate::test_support::{build_routed_wat, command_reply, command_spec, package_zip, wait_until};
use crate::workbench::{StartupWorkbench, WindowStateSnapshot};

mod archive;
mod photo_edits;
mod photo_fallback;
mod wave3;
mod workbench_navigation;

struct TempAppDir {
    path: PathBuf,
}

impl TempAppDir {
    fn new(tag: &str) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("iris-app-model-{tag}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp app dir");
        Self {
            path: iris_core::library::safe_resolve_path(&path),
        }
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempAppDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

struct MockAppSession {
    analysis: iris_core::player::AudioAnalysisMode,
    state: PlaybackState,
    loaded: bool,
    kind: Option<Kind>,
    local_path: Option<PathBuf>,
    plugin_uri: Option<MediaUri>,
    title: Option<String>,
    private_identity: bool,
    has_scoped: bool,
    async_pause: bool,
    fail_speed_submit: bool,
    photo_background: iris_core::photo::PhotoBackground,
    commands: Vec<String>,
    applied_secondary_sub_pos: Option<i64>,
    trace: Rc<RefCell<Vec<&'static str>>>,
    shutdown_count: Cell<usize>,
}

impl MockAppSession {
    fn play_plugin_item(&mut self, plugin: &str, source: &str, entry: &str) {
        self.loaded = true;
        self.state.ended = false;
        self.local_path = None;
        self.plugin_uri = Some(MediaUri::Plugin {
            plugin_id: plugin.into(),
            source_id: source.into(),
            entry_id: entry.into(),
        });
    }

    fn new(local_path: PathBuf) -> Self {
        Self {
            analysis: Default::default(),
            state: PlaybackState {
                duration: 240.0,
                time_pos: 64.5,
                volume: 72.0,
                speed: 1.5,
                subs_visible: true,
                hwdec: "auto-safe".into(),
                ..Default::default()
            },
            loaded: true,
            kind: Some(Kind::Video),
            local_path: Some(local_path),
            plugin_uri: None,
            title: Some("Sample Clip".into()),
            private_identity: false,
            has_scoped: false,
            async_pause: false,
            fail_speed_submit: false,
            photo_background: iris_core::photo::PhotoBackground::default(),
            commands: Vec::new(),
            applied_secondary_sub_pos: None,
            trace: Rc::default(),
            shutdown_count: Cell::new(0),
        }
    }
}

impl SessionPort for MockAppSession {
    fn set_audio_analysis_mode(&mut self, mode: iris_core::player::AudioAnalysisMode) {
        self.analysis = mode;
    }

    type Update = SessionEvent;

    fn coalesce_updates(batch: Vec<SessionEvent>) -> Vec<SessionEvent> {
        batch
    }

    fn state(&self) -> &PlaybackState {
        &self.state
    }

    fn is_loaded(&self) -> bool {
        self.loaded
    }

    fn kind(&self) -> Option<Kind> {
        self.kind
    }

    fn current(&self) -> Option<&Path> {
        self.local_path.as_deref()
    }

    fn current_uri(&self) -> Option<&str> {
        None
    }

    fn current_media_uri(&self) -> Option<MediaUri> {
        self.plugin_uri
            .clone()
            .or_else(|| self.local_path.clone().map(MediaUri::Local))
    }

    fn current_title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    fn may_share_current_identity(&self) -> bool {
        !self.private_identity
    }

    fn display_size(&self) -> (i64, i64) {
        (1920, 1080)
    }

    fn display_rotation(&self) -> u16 {
        0
    }

    fn display_flips(&self) -> (bool, bool) {
        (false, false)
    }

    fn media_stats(&self) -> MediaStats {
        MediaStats::default()
    }

    fn refresh_dynamic_stats(&self, _stats: &mut MediaStats) {}

    fn apply_update<'a>(&mut self, update: &'a SessionEvent) -> Option<&'a SessionEvent> {
        self.state.observe_transport(update);
        match update {
            SessionEvent::Loaded => {
                self.loaded = true;
                self.state.ended = false;
            }
            SessionEvent::Position(pos) => self.state.time_pos = *pos,
            SessionEvent::Paused(paused) => self.state.paused = *paused,
            SessionEvent::Ended(ended) => self.state.ended = *ended,
            SessionEvent::SubTextChanged(text) => {
                self.state.current_sub_text = text.clone();
            }
            _ => {}
        }
        Some(update)
    }

    fn flush_deferred(&mut self) {}

    fn execute(&mut self, command: Command) -> Result<iris_core::player::TransportEffect> {
        let tag = match &command {
            Command::SetSpeed(sp) => {
                self.state.speed = *sp;
                if self.fail_speed_submit {
                    anyhow::bail!("speed submission failed after cache update");
                }
                format!("SetSpeed({sp:.2})")
            }
            Command::SetAspect(asp) => {
                self.state.aspect = *asp;
                format!("SetAspect({asp:?})")
            }
            Command::SetMute(muted) => {
                self.state.muted = *muted;
                format!("SetMute({muted})")
            }
            Command::ToggleMute => {
                self.state.muted = !self.state.muted;
                "ToggleMute".into()
            }
            Command::VolumeBy(delta) => {
                let max = self
                    .state
                    .max_volume
                    .max(iris_core::settings::DEFAULT_MAX_VOLUME);
                self.state.volume = (self.state.volume + *delta).clamp(0., max);
                if self.state.volume > 0. && self.state.muted {
                    self.state.muted = false;
                }
                format!("VolumeBy({delta:.1})")
            }
            Command::SetVolume(vol) => {
                let max = self
                    .state
                    .max_volume
                    .max(iris_core::settings::DEFAULT_MAX_VOLUME);
                self.state.volume = vol.clamp(0., max);
                if self.state.volume > 0. && self.state.muted {
                    self.state.muted = false;
                }
                format!("SetVolume({vol:.1})")
            }
            Command::SetSubVisibility(visible) => {
                self.state.subs_visible = *visible;
                format!("SetSubVisibility({visible})")
            }
            Command::ToggleSubtitles => {
                self.state.subs_visible = !self.state.subs_visible;
                "ToggleSubtitles".into()
            }
            Command::SelectSubtitle(id) => {
                if id.is_some() {
                    self.state.subs_visible = true;
                }
                for tr in &mut self.state.tracks {
                    if tr.kind == TrackKind::Sub {
                        tr.selected = Some(tr.id) == *id;
                    }
                }
                format!("SelectSubtitle({id:?})")
            }
            Command::NextSubtitle => {
                self.state.subs_visible = true;
                "NextSubtitle".into()
            }
            Command::SetVolumeBoost(en) => {
                self.state.max_volume = if *en {
                    iris_core::settings::BOOST_MAX_VOLUME
                } else {
                    iris_core::settings::DEFAULT_MAX_VOLUME
                };
                if !*en && self.state.volume > iris_core::settings::DEFAULT_MAX_VOLUME {
                    self.state.volume = iris_core::settings::DEFAULT_MAX_VOLUME;
                }
                format!("SetVolumeBoost({en})")
            }
            Command::SetSecondarySubPos(pos) => {
                self.state.secondary_sub_pos = *pos;
                format!("SetSecondarySubPos({pos})")
            }
            Command::SetSubStyle { ass_override, .. } => {
                format!("SetSubStyle({ass_override:?})")
            }
            Command::SetLoop(on) => {
                self.state.loop_file = *on;
                format!("SetLoop({on})")
            }
            Command::TogglePlayback => {
                if !self.async_pause {
                    self.state.paused = !self.state.paused;
                    self.state.ended = false;
                }
                "TogglePlayback".into()
            }
            Command::SetPaused(p) => {
                if !self.async_pause {
                    self.state.paused = *p;
                    if !*p {
                        self.state.ended = false;
                    }
                }
                format!("SetPaused({p})")
            }
            Command::SeekAbsolute(s) => format!("SeekAbsolute({s:.1})"),
            Command::SetAudioDevice(dev) => format!("SetAudioDevice({dev})"),
            Command::SetAudioPitchCorrection(on) => format!("SetAudioPitchCorrection({on})"),
            Command::SetAudioNormalizeDownmix(on) => format!("SetAudioNormalizeDownmix({on})"),
            Command::SetAudioDownmixLevels { lfe_downmix, .. } => {
                format!("SetAudioDownmixLevels({lfe_downmix})")
            }
            Command::SetAudioEqPreset(preset) => {
                self.state.audio_eq_preset = *preset;
                format!("SetAudioEqPreset({preset:?})")
            }
            Command::SetVideoEq {
                brightness,
                contrast,
                saturation,
                gamma,
            } => {
                self.state.eq_brightness = *brightness;
                self.state.eq_contrast = *contrast;
                self.state.eq_saturation = *saturation;
                self.state.eq_gamma = *gamma;
                format!("SetVideoEq({brightness},{contrast},{saturation},{gamma})")
            }
            _ => "Command".into(),
        };
        self.commands.push(tag);
        Ok(command.transport_effect())
    }

    fn set_hwdec(&mut self, hwdec: Hwdec) {
        self.commands.push(format!("hwdec:{hwdec:?}"));
    }

    fn set_sub_lang(&mut self, sub_lang: SubLang) {
        self.commands.push(format!("slang:{sub_lang:?}"));
    }

    fn set_sub_scale(&mut self, scale: f64) {
        self.commands.push(format!("sub_scale:{scale:.2}"));
    }

    fn set_on_eof_loop(&mut self, on_eof: OnEof) {
        self.state.loop_file = !self.state.is_live && on_eof.is_loop_file();
        self.commands.push(format!("on_eof:{on_eof:?}"));
    }

    fn set_initial_photo_background(&mut self, background: iris_core::photo::PhotoBackground) {
        self.photo_background = background;
        self.commands.push(format!("init_photo_bg:{background:?}"));
    }

    fn set_photo_background(
        &mut self,
        background: iris_core::photo::PhotoBackground,
    ) -> Result<()> {
        if self.kind != Some(Kind::Photo) || !self.loaded {
            anyhow::bail!("photo is not ready");
        }
        self.photo_background = background;
        self.commands.push(format!("photo_bg:{background:?}"));
        Ok(())
    }

    fn apply_settings(&mut self, settings: &Settings) {
        self.applied_secondary_sub_pos = Some(settings.secondary_sub_pos);
        self.commands.push("apply_settings".into());
    }

    fn recover_unloaded_after_gpu_reset(
        &mut self,
        _settings: &Settings,
        _zoom: f64,
        _pan: [f64; 2],
    ) {
    }

    fn shutdown(&self) {
        self.shutdown_count.set(self.shutdown_count.get() + 1);
        self.trace.borrow_mut().push("session_shutdown");
    }

    fn has_scoped_stream(&self) -> bool {
        self.has_scoped
    }

    fn progress(&self) -> Option<PlayerProgress> {
        self.local_path.clone().map(|path| PlayerProgress::Local {
            path,
            pos: self.state.time_pos,
            dur: self.state.duration,
            eof: self.state.ended,
        })
    }

    fn open_scoped(
        &mut self,
        _scoped: Arc<ScopedPlayback>,
        _uri: MediaUri,
        _settings: &Settings,
        _start: iris_core::player::ScopedStart,
    ) -> Result<()> {
        self.has_scoped = true;
        Ok(())
    }

    fn set_private_identity(&mut self, private: bool) {
        self.private_identity = private;
    }

    fn stop(&mut self) -> Result<()> {
        // Session::stop enters Idle. An unloaded session with a timed kind
        // still represents an opening item and can legitimately hold a claim.
        self.loaded = false;
        self.kind = None;
        self.local_path = None;
        self.plugin_uri = None;
        self.title = None;
        self.has_scoped = false;
        Ok(())
    }

    fn release_scoped(&mut self) {
        if self.has_scoped {
            self.has_scoped = false;
            self.local_path = None;
            self.plugin_uri = None;
            self.loaded = false;
        }
    }

    fn set_plugin_timeline(&mut self, _owner: String, _chapters: &[Chapter]) -> Result<()> {
        Ok(())
    }

    fn attach_plugin_track(&mut self, _track: Arc<dyn ExternalTrack>) -> Result<()> {
        Ok(())
    }

    fn revoke_plugin_tracks(&mut self, _owner: &str) {}

    fn set_monitor_lut(&mut self, _filter: Option<Arc<dyn MonitorLutFilter>>) -> Result<()> {
        Ok(())
    }
}

fn test_catalog(locations: LocationStore, store: Store) -> CatalogController {
    CatalogController::with_stores(
        locations,
        store,
        SidebarMode::Browse,
        SortBy::Name,
        SortOrder::Asc,
    )
}

fn build_test_app_model(dir: &TempAppDir) -> (AppModel<MockAppSession>, PathBuf, PathBuf, PathBuf) {
    let now = Instant::now();
    let media_file = dir.join("episode-01.mp4");
    std::fs::write(&media_file, b"stub").unwrap();
    let settings_file = dir.join("settings.conf");
    let keymap_file = dir.join("keymap.json");
    let store_dir = dir.join("store");
    std::fs::create_dir_all(&store_dir).unwrap();
    let locations_file = dir.join("locations.json");
    let plugins_dir = dir.join("plugins-v2");

    let startup = StartupWorkbench::from_paths(settings_file.clone(), keymap_file);
    let host = PluginHost::open_in(
        &plugins_dir,
        CredentialVault::in_memory(),
        &startup.settings().disabled_plugins,
        false,
    )
    .unwrap();
    let (plugins, _wake_rx) = PluginController::open_window(
        host,
        &startup.settings().disabled_plugins,
        &startup.settings().theme_id,
        now,
    );
    let store = Store::load_from_dir(&store_dir);
    let locations = LocationStore::load_from(&locations_file);
    let catalog = test_catalog(locations, store);
    let playback = PlaybackOrchestrator::new(MockAppSession::new(media_file.clone()), now);
    let mut app = AppModel::from_parts(playback, catalog, plugins, startup.workbench);
    app.apply_startup_session_settings();
    (app, settings_file, store_dir, media_file)
}

// A valid 16 × 10 RGB PNG.
const PNG_16X10: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 16, 0, 0, 0, 10, 8, 2,
    0, 0, 0, 50, 220, 73, 203, 0, 0, 0, 20, 73, 68, 65, 84, 120, 156, 99, 152, 146, 168, 74, 18,
    98, 24, 213, 48, 52, 53, 0, 0, 254, 98, 176, 65, 217, 35, 84, 0, 0, 0, 0, 0, 73, 69, 78, 68,
    174, 66, 96, 130,
];

fn build_headless_app(dir: &TempAppDir) -> AppModel<Session> {
    let (parts, _, _, _) = build_test_app_model(dir);
    let (player, _rx) =
        PlaybackOrchestrator::open_window(Session::new_headless(true).unwrap(), Instant::now())
            .unwrap();
    let mut app = AppModel::from_parts(player, parts.catalog, parts.plugins, parts.workbench);
    app.apply_startup_session_settings();
    app
}

fn shared_test_window<S: SessionPort>(
    dir: &TempAppDir,
    wb: crate::workbench::WorkbenchController,
    playback: PlaybackOrchestrator<S>,
    host: &Arc<PluginHost>,
    updater: &Arc<iris_plugin_host::PluginUpdaterHandle>,
) -> AppModel<S> {
    let (plugins, _wake) = PluginController::open_shared_window(
        Arc::clone(host),
        Arc::clone(updater),
        &wb.settings().disabled_plugins,
        &wb.settings().theme_id,
        Instant::now(),
    );
    let catalog = test_catalog(
        LocationStore::load_from(&dir.join("locations.json")),
        Store::load_from_dir(&dir.join("store")),
    );
    AppModel::from_parts(playback, catalog, plugins, wb)
}

#[test]
fn updater_policy_from_settings_backup_or_portable_import_cancels_the_same_live_job_once() {
    use std::io::{BufRead, BufReader, ErrorKind, Read};
    use std::net::TcpListener;
    use std::time::Duration;

    use iris_core::backup::BackupSelection;
    use iris_core::portable_import::probe_portable_import_in;
    use iris_core::settings::AutoUpdateMode::{AutoDownload, Off};
    use iris_updater::{UpdaterEvent, UpdaterState};

    use crate::updater::{APP_UPDATER_TEST_LOCK, UpdaterController, UpdaterTransition};

    let _serial = APP_UPDATER_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let source = TempAppDir::new("updater-source");
    let (mut template, _, _, _) = build_test_app_model(&source);
    template.workbench_mut().set_auto_update_mode(Off).unwrap();
    let selection = BackupSelection {
        settings: true,
        keymap: false,
        bookmarks: false,
        presets: false,
    };
    let bundle = template
        .export_profile_bundle_json("1.0.0", selection)
        .unwrap();
    let portable_source = TempAppDir::new("updater-portable");
    template
        .settings()
        .save_to(&portable_source.join("settings.conf"))
        .unwrap();

    for entry in ["settings", "backup", "portable"] {
        let target = TempAppDir::new(entry);
        let (mut app, settings, _, _) = build_test_app_model(&target);
        let peer_dir = TempAppDir::new("updater-peer");
        let (mut peer, _, _, _) = build_test_app_model(&peer_dir);
        peer.workbench = app.clone_workbench_for_secondary_window().workbench;
        let now = Instant::now();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert_eq!(app.settings().auto_update, AutoDownload);
        let mut updater = UpdaterController::loopback(port, app.settings().auto_update);
        let mut rx = updater.take_receiver().unwrap();
        assert!(updater.check_for_updates(None, now));
        assert!(!updater.check_for_updates(Some(1), now));
        let mut connection = None;
        wait_until("one local update check", || {
            connection = listener.accept().ok().map(|(stream, _)| stream);
            connection.is_some()
        });
        let stream = connection.unwrap();
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut request = BufReader::new(stream);
        let mut line = String::new();
        request.read_line(&mut line).unwrap();
        assert!(line.starts_with("GET /latest.json "));
        loop {
            line.clear();
            assert!(request.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
        }
        let event = rx.try_recv().unwrap();
        let UpdaterEvent::StateChanged { job_id, .. } = &event;
        let job_id = *job_id;
        assert!(updater.apply_event(event).state_changed);
        for window in [&mut app, &mut peer] {
            window.mirror_updater_state(updater.state().clone());
            assert_eq!(
                window.updater_state(),
                &UpdaterState::Checking { manual: false }
            );
        }

        // Invalid input must leave the old preference and its real request intact.
        assert!(
            app.import_profile_bundle_bytes(b"invalid", selection, now)
                .is_err()
        );
        assert!(
            !updater.set_mode(
                app.export_workbench_sync_snapshot()
                    .active_settings
                    .auto_update,
                now
            )
        );
        assert!(updater.is_busy());
        let change = match entry {
            "settings" => app.workbench_mut().set_auto_update_mode(Off).unwrap(),
            "backup" => {
                app.import_profile_bundle_bytes(bundle.as_bytes(), selection, now)
                    .unwrap()
                    .0
                    .workbench
            }
            "portable" => {
                let candidate =
                    probe_portable_import_in(&portable_source.path, &target.path).unwrap();
                app.import_portable_profile_from(&candidate, now, |_| {})
                    .unwrap()
                    .0
                    .workbench
            }
            _ => unreachable!(),
        };
        assert!(change.changed);
        let snapshot = app.export_workbench_sync_snapshot();
        let mode = snapshot.active_settings.auto_update;
        assert_eq!(mode, Off);
        assert!(updater.set_mode(mode, now));
        peer.apply_workbench_sync_snapshot(&snapshot);
        assert!(!updater.set_mode(peer.settings().auto_update, now));
        assert!(!updater.is_busy());
        assert_eq!(updater.state(), &UpdaterState::Idle);
        match request.read(&mut [0]) {
            Ok(0) => {}
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
                ) => {}
            read => panic!("{entry} left updater request {job_id} open: {read:?}"),
        }
        assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);

        eprintln!("updater {entry}: started=1, cancelled=1, job={job_id}");
        let late = UpdaterEvent::StateChanged {
            job_id,
            state: UpdaterState::UpToDate {
                current_version: "0.0.1".into(),
                manual: true,
            },
        };
        assert_eq!(updater.apply_event(late), UpdaterTransition::default());
        for window in [&mut app, &mut peer] {
            window.mirror_updater_state(updater.state().clone());
            assert_eq!(window.updater_state(), &UpdaterState::Idle);
            assert_eq!(
                window
                    .clone_workbench_for_secondary_window()
                    .settings()
                    .auto_update,
                Off
            );
        }
        let startup = StartupWorkbench::from_paths(settings, target.join("keymap.json"));
        assert_eq!(startup.settings().auto_update, Off);
        let mut restarted = UpdaterController::loopback(port, startup.settings().auto_update);
        assert!(!restarted.check_for_updates(None, now));
    }
}

#[test]
fn telemetry_gates_follow_the_profile_and_restores_cannot_reenable_uploads() {
    use crate::telemetry::TelemetryPolicy::{Activity, Diagnostics, Off};
    use iris_core::backup::BackupSelection;

    let dir = TempAppDir::new("telemetry");
    let (mut app, path, _, _) = build_test_app_model(&dir);
    let peer_dir = TempAppDir::new("telemetry-peer");
    let (mut peer, _, _, _) = build_test_app_model(&peer_dir);
    peer.workbench = app.clone_workbench_for_secondary_window().workbench;
    let backup = app
        .export_profile_bundle_json("1.0.0", BackupSelection::default())
        .unwrap();
    assert_eq!(app.telemetry_policy(), Diagnostics);
    assert!(app.workbench_mut().set_telemetry_errors(false).changed);
    assert_eq!(app.telemetry_policy(), Activity);
    app.set_privacy_mode(true);
    assert_eq!(app.telemetry_policy(), Off);
    app.set_privacy_mode(false);
    assert_eq!(app.telemetry_policy(), Activity);
    assert!(app.workbench_mut().set_telemetry_enabled(false).changed);
    assert!(!app.workbench_mut().set_telemetry_enabled(false).changed);
    peer.apply_workbench_sync_snapshot(&app.export_workbench_sync_snapshot());
    assert_eq!(peer.telemetry_policy(), Off);
    assert!(!peer.settings().telemetry_errors);
    app.import_profile_bundle_bytes(
        backup.as_bytes(),
        BackupSelection::default(),
        Instant::now(),
    )
    .unwrap();
    assert_eq!(app.telemetry_policy(), Off);
    let persisted = Settings::load_from(&path);
    assert!(!persisted.telemetry_enabled && !persisted.telemetry_errors);
    app.workbench_mut().set_telemetry_enabled(true);
    assert_eq!(app.telemetry_policy(), Activity);
    app.launch_mode = crate::LaunchMode::SafeMode(crate::SafeModeReason::CliFlag);
    assert_eq!(app.telemetry_policy(), Off);
    app.launch_mode = crate::LaunchMode::Normal;
    for invalid in [
        "privacy_mode = maybe",
        "telemetry_enabled = no",
        "telemetry_errors = invalid",
        "broken",
    ] {
        std::fs::write(&path, invalid).unwrap();
        app.workbench =
            StartupWorkbench::from_paths(path.clone(), dir.join("keymap.json")).workbench;
        assert!(app.workbench.is_settings_write_blocked());
        assert_eq!(app.telemetry_policy(), Off);
        app.workbench_mut().set_telemetry_enabled(false);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), invalid);
    }
}

#[test]
fn telemetry_follows_save_failure_retry_and_write_protection_across_windows() {
    use crate::telemetry::TelemetryPolicy::{Activity, Diagnostics, Off};
    use iris_core::portable_import::{PortableImportError, probe_portable_import_in};

    let dir = TempAppDir::new("telemetry-retry");
    let (mut first, path, _, _) = build_test_app_model(&dir);
    let peer_dir = TempAppDir::new("telemetry-retry-peer");
    let (mut peer, _, _, _) = build_test_app_model(&peer_dir);
    peer.workbench = first.clone_workbench_for_secondary_window().workbench;
    first.playback.session_mut().commands.clear();
    peer.playback.session_mut().commands.clear();
    assert_eq!(first.telemetry_policy(), Diagnostics);

    std::fs::create_dir(&path).unwrap();
    assert!(first.workbench_mut().set_telemetry_errors(false).changed);
    assert!(first.workbench().settings_save_pending());
    assert_eq!(first.telemetry_policy(), Off);
    peer.apply_workbench_sync_snapshot(&first.export_workbench_sync_snapshot());
    assert_eq!(peer.telemetry_policy(), Off);
    std::fs::remove_dir(&path).unwrap();
    let standard = TempAppDir::new("telemetry-standard");
    Settings::default()
        .save_to(&standard.join("settings.conf"))
        .unwrap();
    let candidate = probe_portable_import_in(&standard.path, &dir.path).unwrap();
    assert!(matches!(
        peer.import_portable_profile_from(&candidate, Instant::now(), |_| {}),
        Err(PortableImportError::TargetWriteBlocked(_))
    ));
    assert!(!path.exists());
    assert!(peer.workbench_mut().retry_settings_save());
    first.apply_workbench_sync_snapshot(&peer.export_workbench_sync_snapshot());
    assert_eq!(first.telemetry_policy(), Activity);
    assert_eq!(peer.telemetry_policy(), Activity);
    assert!(!Settings::load_from(&path).telemetry_errors);

    let corrupt = "telemetry_enabled = malformed\n";
    std::fs::write(&path, corrupt).unwrap();
    assert!(peer.workbench_mut().set_telemetry_errors(true).changed);
    assert!(peer.workbench().is_settings_write_blocked());
    first.apply_workbench_sync_snapshot(&peer.export_workbench_sync_snapshot());
    assert_eq!(first.telemetry_policy(), Off);
    assert_eq!(peer.telemetry_policy(), Off);
    assert_eq!(std::fs::read_to_string(path).unwrap(), corrupt);
    assert!(first.playback.session().commands.is_empty());
    assert!(peer.playback.session().commands.is_empty());
}

#[test]
fn photo_selection_tracks_an_in_flight_turn_without_retargeting_the_player() {
    use iris_core::catalog::LocalDirectory;
    use iris_core::library::entry_from_path;

    let dir = TempAppDir::new("photo-selection");
    let (mut app, _, _, video) = build_test_app_model(&dir);
    let [a, b, c] = ["a.jpg", "b.jpg", "c.jpg"].map(|name| dir.join(name));
    let current = MediaUri::Local(a.clone());
    app.playback.session_mut().kind = Some(Kind::Photo);
    app.playback.session_mut().local_path = Some(a.clone());
    app.workbench.settings.photo_filmstrip = true;
    app.catalog.set_local_directory(
        LocalDirectory {
            folder: Some(dir.path.clone()),
            entries: [a.clone(), b.clone(), c.clone(), video.clone()]
                .into_iter()
                .map(|path| entry_from_path(path).unwrap())
                .collect(),
            subfolders: vec![],
        },
        &app.plugins,
        Some(&current),
        Some(&a),
    );
    assert_eq!(app.selected_photo_index(), Some(0));
    let first = app.begin_local_open(Some(b.clone()));
    assert_eq!(app.selected_photo_index(), Some(1));
    assert_eq!(
        app.prioritized_filmstrip_window()[0],
        MediaUri::Local(b.clone())
    );
    let Some(StepAction::OpenMediaUri { uri, .. }) = app.photo_step_target(1) else {
        panic!("expected third photo");
    };
    assert_eq!(uri.as_local_path(), Some(c.as_path()));
    app.begin_local_open(Some(c.clone()));
    assert!(!app.playback.accept_prepared_load(first));
    assert_eq!(app.selected_photo_index(), Some(2));
    assert_eq!(app.prioritized_filmstrip_window()[0], MediaUri::Local(c));
    assert_eq!(app.playback.view().current(), Some(a.as_path()));
    app.cancel_in_flight_media_loads();
    assert_eq!(app.selected_photo_index(), Some(0));
    assert_eq!(
        app.prioritized_filmstrip_window()[0],
        MediaUri::Local(a.clone())
    );
    let failed = app.begin_local_open(Some(b));
    assert!(app.playback.accept_prepared_load(failed));
    app.playback.on_media_open_failed(Instant::now());
    assert_eq!(app.prioritized_filmstrip_window()[0], MediaUri::Local(a));
    for outside in [video, dir.join("different-folder/image.jpg")] {
        app.begin_local_open(Some(outside));
        assert_eq!(app.selected_photo_index(), Some(0));
        app.cancel_in_flight_media_loads();
    }
    assert!(app.push_queue_item(QueueItem::new(current, "a", Kind::Photo)));
    assert_eq!(app.selected_photo_index(), None);
    assert!(app.prioritized_filmstrip_window().is_empty());
}

#[test]
fn photo_comparison_cannot_leave_the_local_album_in_a_mixed_queue() {
    let dir = TempAppDir::new("photo-compare-queue");
    let path = dir.join("a.jpg");
    let current = MediaUri::from(path.clone());
    for (other, supported) in [
        (MediaUri::from(dir.join("b.jpg")), true),
        (MediaUri::from(dir.join("other/b.jpg")), false),
        (
            MediaUri::HttpUrl("https://example.invalid/b.jpg".into()),
            false,
        ),
        (
            MediaUri::Plugin {
                plugin_id: "sample".into(),
                source_id: "photos".into(),
                entry_id: "b".into(),
            },
            false,
        ),
    ] {
        let profile = TempAppDir::new("photo-compare-profile");
        let (mut app, _, _, _) = build_test_app_model(&profile);
        app.playback.session_mut().kind = Some(Kind::Photo);
        app.playback.session_mut().local_path = Some(path.clone());
        assert!(app.push_queue_item(QueueItem::new(current.clone(), "a", Kind::Photo)));
        assert!(app.push_queue_item(QueueItem::new(other.clone(), "b", Kind::Photo)));
        assert!(
            matches!(app.photo_step_target(1), Some(StepAction::OpenMediaUri { uri, .. }) if uri == other)
        );
        assert_eq!(app.photo_compare_target().is_some(), supported, "{other}");
    }
}

#[test]
fn photo_rating_and_colour_follow_the_original_file_across_navigation() {
    let dir = TempAppDir::new("photo-annotations");
    let (mut app, _, store_dir, _) = build_test_app_model(&dir);
    let a = dir.join("A.jpg");
    let b = dir.join("B.jpg");
    std::fs::write(&a, b"original").unwrap();
    app.playback.session_mut().kind = Some(Kind::Photo);
    app.playback.session_mut().loaded = true;
    for edit in [
        AnnotationEdit::Color {
            color: Some(ColorLabel::Green),
        },
        AnnotationEdit::Rating { rating: 4 },
        AnnotationEdit::Rating { rating: 0 },
    ] {
        app.playback.session_mut().local_path = Some(a.clone());
        let expected = if let AnnotationEdit::Rating { rating } = &edit {
            *rating
        } else {
            0
        };
        let pending = app.begin_host_annotation(Some(edit)).unwrap().unwrap();
        let job_id = pending.job_id;
        assert!(app.advance_plugin_media().0);
        app.playback.session_mut().local_path = Some(b.clone());
        // Start the actual storage transaction only *after* changing the session.
        let (result, _lease) = pending.host_job.run(
            &pending.target,
            &pending.uri,
            pending.edit.as_ref(),
            &pending.cancel,
        );
        assert!(result.is_ok(), "navigation cancelled a confirmed edit");
        app.finish_host_annotation(job_id, true, result);
        let disk = Store::load_from_dir(&store_dir);
        for store in [&disk, app.catalog.store()] {
            let saved = store.annotations(&MediaUri::Local(a.clone())).unwrap();
            assert_eq!(
                (saved.rating, saved.color),
                (expected, Some(ColorLabel::Green))
            );
            assert!(store.annotations(&MediaUri::Local(b.clone())).is_none());
        }
    }
    assert_eq!(std::fs::read(a).unwrap(), b"original");
}

#[test]
fn photo_edits_are_rejected_during_local_and_remote_loads_and_before_decode() {
    let dir = TempAppDir::new("photo-not-ready");
    let (mut app, _, store_dir, _) = build_test_app_model(&dir);
    app.playback.session_mut().kind = Some(Kind::Photo);
    let rate = Some(AnnotationEdit::Rating { rating: 4 });
    app.playback.session_mut().loaded = false;
    assert!(app.begin_host_annotation(rate.clone()).is_err());
    app.playback.session_mut().loaded = true;
    app.begin_local_open(Some(dir.join("B.jpg")));
    assert!(app.begin_host_annotation(rate.clone()).is_err());
    app.cancel_in_flight_media_loads();
    let _remote =
        app.begin_remote_stream_open(&MediaUri::HttpUrl("https://example.org/probe".into()));
    assert!(app.playback.pending_path().is_none());
    assert!(app.begin_host_annotation(rate).is_err());
    assert!(
        app.begin_host_annotation(Some(AnnotationEdit::Color { color: None }))
            .is_err()
    );
    assert!(!store_dir.join("annotations.json").exists());
}

#[test]
fn photo_annotation_visibility_and_access_follow_privacy_and_session_identity() {
    let dir = TempAppDir::new("photo-private");
    let (mut app, _, store_dir, _) = build_test_app_model(&dir);
    app.playback.session_mut().kind = Some(Kind::Photo);
    assert!(app.can_access_photo_annotations());
    for (privacy, private_identity) in [(true, false), (true, true), (false, true)] {
        app.set_privacy_mode(privacy);
        app.playback.session_mut().private_identity = private_identity;
        assert!(!app.can_access_photo_annotations());
        assert!(app.begin_host_annotation(None).unwrap().is_none());
        assert!(
            app.begin_host_annotation(Some(AnnotationEdit::Rating { rating: 4 }))
                .is_err()
        );
    }
    app.playback.session_mut().private_identity = false;
    assert!(app.can_access_photo_annotations());
    assert!(!store_dir.join("annotations.json").exists());
}

#[test]
fn photo_navigation_cancels_reads_and_privacy_and_shutdown_still_cancel_writes() {
    for boundary in ["refresh", "privacy", "shutdown", "video"] {
        let dir = TempAppDir::new("photo-cancel");
        let (mut app, _, store_dir, _) = build_test_app_model(&dir);
        if boundary != "video" {
            app.playback.session_mut().kind = Some(Kind::Photo);
        }
        app.playback.session_mut().loaded = true;
        let edit = (boundary != "refresh").then_some(AnnotationEdit::Rating { rating: 4 });
        let pending = app.begin_host_annotation(edit).unwrap().unwrap();
        match boundary {
            "refresh" | "video" => assert!(app.advance_plugin_media().0),
            "privacy" => {
                app.set_privacy_mode(true);
            }
            "shutdown" => app.shutdown_plugins(),
            _ => unreachable!(),
        }
        let (result, _lease) = pending.host_job.run(
            &pending.target,
            &pending.uri,
            pending.edit.as_ref(),
            &pending.cancel,
        );
        assert!(matches!(result, Err(ErrorCode::Cancelled)), "{boundary}");
        assert!(!store_dir.join("annotations.json").exists());
    }
}

#[test]
fn failed_restore_guards_survive_sibling_refresh_pending_edits_and_new_windows() {
    let dir = TempAppDir::new("restore-source");
    let (mut source, settings, _, _) = build_test_app_model(&dir);
    let locations = dir.join("locations.json");
    let old = source.export_workbench_sync_snapshot();
    source.catalog.locations_mut().block_writes();
    source.workbench.keymap.block_writes();
    source.workbench.presets.block_writes();
    source.workbench.preset_rt.block_settings_writes();
    let guarded = source.export_workbench_sync_snapshot();
    let independent = r#"{ "bookmarks" : [] }"#;
    for pending in [false, true] {
        let peer_dir = TempAppDir::new("restore-peer");
        let (mut peer, _, _, _) = build_test_app_model(&peer_dir);
        assert!(
            !peer.inherit_workbench_write_blocks(&guarded),
            "other profiles are independent"
        );
        peer.workbench =
            StartupWorkbench::from_paths(settings.clone(), dir.join("keymap.json")).workbench;
        *peer.catalog.locations_mut() = LocationStore::load_from(&locations);
        std::fs::write(&locations, independent).unwrap();
        peer.playback.session_mut().commands.clear();
        if pending {
            peer.workbench.settings.privacy_mode = true;
            assert!(peer.inherit_workbench_write_blocks(&guarded));
            assert!(peer.settings().privacy_mode);
        } else {
            assert!(peer.apply_workbench_sync_snapshot(&guarded).changed);
        }
        assert!(peer.playback.session().commands.is_empty());
        peer.apply_workbench_sync_snapshot(&old);
        peer.refresh_shared_stores();
        assert!(peer.workbench().is_settings_write_blocked());
        assert!(peer.workbench().keymap().is_write_blocked());
        assert!(peer.workbench().is_presets_write_blocked());
        assert!(peer.catalog().locations().is_write_blocked());
        assert!(!LocationStore::load_from(&locations).is_write_blocked());
        let startup = peer.clone_workbench_for_secondary_window();
        let (workbench, mut fresh) = startup.into_parts();
        assert!(workbench.is_settings_write_blocked());
        assert!(workbench.keymap().is_write_blocked());
        assert!(workbench.is_presets_write_blocked());
        fresh.reload();
        assert!(fresh.replace_bookmarks(Vec::new()).is_err());
        assert_eq!(std::fs::read_to_string(&locations).unwrap(), independent);
    }
}

#[test]
fn failed_portable_import_protects_repaired_settings_from_both_windows() {
    use iris_core::portable_import::{PortableImportError, probe_portable_import_in};

    let target = TempAppDir::new("portable-target");
    let source = TempAppDir::new("portable-source");
    let (mut app, settings, _, _) = build_test_app_model(&target);
    let peer_dir = TempAppDir::new("portable-peer");
    let (mut peer, _, _, _) = build_test_app_model(&peer_dir);
    peer.workbench = app.clone_workbench_for_secondary_window().workbench;

    let import = |app: &mut AppModel<MockAppSession>| {
        let candidate = probe_portable_import_in(&source.path, &target.path).unwrap();
        app.import_portable_profile_from(&candidate, Instant::now(), |_| {
            panic!("failed import must not retire edits")
        })
        .unwrap_err()
    };
    std::fs::write(source.join("settings.conf"), "invalid").unwrap();
    assert!(matches!(
        import(&mut app),
        PortableImportError::InvalidSourceFile { .. }
    ));
    assert!(app.write_blocked_configs().is_empty());

    // A target damaged after both windows loaded must stay protected after repair.
    std::fs::write(source.join("settings.conf"), "theme_id = daylight\n").unwrap();
    std::fs::write(&settings, "invalid").unwrap();
    assert_eq!(
        import(&mut app),
        PortableImportError::TargetWriteBlocked(vec!["settings.conf"])
    );
    peer.apply_workbench_sync_snapshot(&app.export_workbench_sync_snapshot());
    let repaired = "privacy_mode = true\n";
    std::fs::write(&settings, repaired).unwrap();
    for window in [&mut app, &mut peer] {
        assert_eq!(window.write_blocked_configs(), vec!["settings.conf"]);
        window.persist_shutdown_state(Some(WindowStateSnapshot {
            normal_origin: None,
            normal_size: Some((1100.0, 700.0)),
            maximized: false,
            fullscreen: false,
        }));
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), repaired);
    }
}

#[cfg(unix)]
#[test]
fn failed_restore_protects_a_new_keymap_symlink_from_edits_in_both_windows() {
    use iris_core::backup::{BackupError, BackupSelection};
    use iris_core::keymap::KeymapScheme;

    let dir = TempAppDir::new("restore-link");
    let (mut source, _, _, _) = build_test_app_model(&dir);
    let peer_dir = TempAppDir::new("restore-link-peer");
    let (mut peer, _, _, _) = build_test_app_model(&peer_dir);
    peer.workbench = source.clone_workbench_for_secondary_window().workbench;
    let selection = BackupSelection {
        settings: false,
        keymap: true,
        bookmarks: false,
        presets: false,
    };
    let bundle = source
        .export_profile_bundle_json("1.0.0", selection)
        .unwrap();
    let keymap = dir.join("keymap.json");
    let target = dir.join("independent.json");
    std::fs::write(&target, "{}").unwrap();
    std::os::unix::fs::symlink(&target, &keymap).unwrap();

    let err = source
        .import_profile_bundle_bytes(bundle.as_bytes(), selection, Instant::now())
        .unwrap_err();
    assert_eq!(err, BackupError::WriteBlocked(vec!["keymap.json"]));
    assert!(
        peer.apply_workbench_sync_snapshot(&source.export_workbench_sync_snapshot())
            .changed
    );
    for window in [&mut source, &mut peer] {
        assert_eq!(window.write_blocked_configs(), vec!["keymap.json"]);
        window.workbench_mut().set_keymap_scheme(KeymapScheme::Iina);
        assert_eq!(std::fs::read_link(&keymap).unwrap(), target);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "{}");
    }
}

#[test]
fn screenshot_directory_is_saved_exactly_or_left_unchanged() {
    let dir = TempAppDir::new("screenshot-directory");
    let (mut app, settings, _, _) = build_test_app_model(&dir);
    let shots = dir.join("中文 Shots");
    std::fs::create_dir(&shots).unwrap();
    let path = shots.to_str().unwrap();
    app.set_screenshot_dir(path).unwrap();
    assert_eq!(Settings::load_from(&settings).screenshot_dir, path);
    let original = std::fs::read(&settings).unwrap();
    for invalid in [
        format!("{path} "),
        format!("{path}\tMore"),
        format!("{path}{}图", "a".repeat(1023 - path.len())),
        "relative".to_owned(),
    ] {
        assert!(app.set_screenshot_dir(&invalid).is_err());
        assert_eq!(app.settings().screenshot_dir, path);
        assert_eq!(std::fs::read(&settings).unwrap(), original);
    }
    app.set_screenshot_dir("").unwrap();
    assert!(Settings::load_from(&settings).screenshot_dir.is_empty());

    // A late disk edit must not be silently trimmed or allow a later save
    // to overwrite the original. Other understood preferences still apply.
    let damaged = format!("privacy_mode = true\nscreenshot_dir = {path} \n");
    std::fs::write(&settings, &damaged).unwrap();
    let loaded = Settings::load_from_checked(&settings);
    assert!(loaded.is_write_blocked());
    assert!(loaded.settings.privacy_mode);
    assert!(loaded.settings.screenshot_dir.is_empty());
    assert!(app.set_screenshot_dir(path).is_err());
    assert!(app.settings().screenshot_dir.is_empty());
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), damaged);
}

#[test]
fn sibling_settings_retry_redraws_without_resetting_session_overrides() {
    let dir = TempAppDir::new("sync-save-status");
    let (mut peer, settings, _, _) = build_test_app_model(&dir);
    let mut source = peer.clone_workbench_for_secondary_window().workbench;
    peer.workbench.settings.window_width = Some(937.);
    peer.playback.session_mut().commands.clear();

    // A changed setting still reaches the player even when saving failed.
    std::fs::create_dir(&settings).unwrap();
    source.set_on_eof(OnEof::Next);
    assert!(source.settings_save_pending());
    assert!(
        peer.apply_workbench_sync_snapshot(&source.export_sync_snapshot())
            .changed
    );
    assert_eq!(peer.settings().on_eof, OnEof::Next);
    assert_eq!(peer.playback.session().commands, ["apply_settings"]);
    assert!(peer.workbench().settings_save_pending());

    // A plugin may override loop-file without changing the user's preference.
    peer.playback
        .session_mut()
        .execute(Command::SetLoop(true))
        .unwrap();
    peer.playback.session_mut().commands.clear();
    std::fs::remove_dir(&settings).unwrap();
    assert!(source.retry_settings_save());
    assert!(
        peer.apply_workbench_sync_snapshot(&source.export_sync_snapshot())
            .changed
    );
    assert!(!peer.workbench().settings_save_pending());
    assert_eq!(peer.settings().window_width, Some(937.));
    assert!(peer.playback.session().commands.is_empty());
    assert!(peer.playback.session().state.loop_file);
}

#[test]
fn app_model_orchestrates_settings_chrome_style_appearance_reset_and_two_phase_shutdown() {
    let dir = TempAppDir::new("e2e");
    let (mut app, settings_file, records_file, media_file) = build_test_app_model(&dir);
    let trace = Rc::clone(&app.playback.session().trace);
    let now = Instant::now();

    // 1. Fresh defaults: sidebar starts closed, standard frame + dock, OSD TopCenter.
    assert!(!app.settings().directory_open);
    assert_eq!(app.settings().window_frame, WindowFrame::Standard);
    assert_eq!(app.settings().dock_style, DockStyle::Standard);
    assert_eq!(app.settings().osd_anchor, OsdAnchor::TopCenter);
    assert!(app.set_speed(1.25).0.error.is_none());
    assert!(app.set_volume(72.0, now).0.error.is_none());

    // 2. Playback & track settings forward to `SessionPort` AND persist to `settings.conf`.
    app.set_hwdec(Hwdec::Off);
    app.set_sub_lang(SubLang::En);
    app.step_sub_scale(0.1);
    app.step_secondary_sub_pos(5);
    assert_eq!(app.settings().secondary_sub_pos, 5);
    app.set_on_eof(OnEof::Loop);
    let (audio_out, _) = app.set_audio_device("dac-usb".into());
    assert!(audio_out.error.is_none());
    let (eq_out, _) = app.set_video_eq(EqChannel::Brightness, 12);
    assert!(eq_out.error.is_none());
    let persisted = Settings::load_from(&settings_file);
    assert_eq!(persisted.secondary_sub_pos, 5);
    assert_eq!(persisted.sub_pos, Settings::default().sub_pos);
    assert_eq!(
        (
            persisted.video_eq_brightness,
            persisted.video_eq_contrast,
            persisted.video_eq_saturation,
            persisted.video_eq_gamma,
        ),
        (12, 0, 0, 0)
    );
    // Transient overlay-titlebar clearance lifts only the live mpv position:
    // the persisted setting and file stay at the user's value.
    let cleared = app.set_secondary_subtitle_clearance(4);
    assert!(cleared.error.is_none() && cleared.osd.is_none());
    assert_eq!(app.secondary_subtitle_clearance(), 4);
    assert_eq!(app.settings().secondary_sub_pos, 5);
    assert_eq!(app.effective_secondary_sub_pos(), 9);
    assert_eq!(app.playback.session().state().secondary_sub_pos, 9);
    assert_eq!(Settings::load_from(&settings_file).secondary_sub_pos, 5);
    // Stepping while the titlebar is shown announces the persisted value but
    // pushes value + clearance to mpv.
    let (step_out, _) = app.step_secondary_sub_pos(5);
    assert_eq!(step_out.osd.as_deref(), Some("副字幕位置 · 10%"));
    assert_eq!(app.settings().secondary_sub_pos, 10);
    assert_eq!(app.playback.session().state().secondary_sub_pos, 14);
    // A live settings re-apply (sibling sync / preset) keeps the effective value.
    assert_eq!(app.session_settings().secondary_sub_pos, 14);
    // Clearing the clearance restores the user's value without an OSD.
    let restored = app.set_secondary_subtitle_clearance(0);
    assert!(restored.error.is_none() && restored.osd.is_none());
    assert_eq!(app.effective_secondary_sub_pos(), 10);
    assert_eq!(app.playback.session().state().secondary_sub_pos, 10);
    // Resetting returns to the 0% top-edge default (with no clearance active).
    let (reset_out, _) = app.reset_secondary_sub_pos();
    assert_eq!(reset_out.osd.as_deref(), Some("副字幕位置 · 0%"));
    assert_eq!(app.settings().secondary_sub_pos, 0);
    assert_eq!(app.playback.session().state().secondary_sub_pos, 0);
    assert_eq!(Settings::load_from(&settings_file).secondary_sub_pos, 0);
    // Stacking the secondary subtitle directly above the primary one ignores
    // the persisted independent position and the titlebar clearance, and upgrades
    // live ASS override (`No -> Scale`) without mutating persisted `sub_ass_override`.
    assert_eq!(
        app.settings().sub_ass_override,
        iris_core::settings::AssOverride::No
    );
    let (follow_out, follow_wb) = app.set_secondary_sub_follow_primary(true);
    assert!(follow_out.error.is_none());
    assert!(follow_wb.changed);
    assert!(app.settings().secondary_sub_follow_primary);
    assert_eq!(
        app.settings().sub_ass_override,
        iris_core::settings::AssOverride::No
    );
    assert_eq!(
        app.session_settings().sub_ass_override,
        iris_core::settings::AssOverride::Scale
    );
    assert_eq!(
        app.playback.session().commands.last().map(String::as_str),
        Some("SetSubStyle(Scale)")
    );
    assert_eq!(app.settings().sub_pos, 100);
    assert_eq!(app.settings().secondary_sub_gap, 10);
    assert_eq!(app.effective_secondary_sub_pos(), 90);
    assert_eq!(app.playback.session().state().secondary_sub_pos, 90);
    assert_eq!(app.session_settings().secondary_sub_pos, 90);
    // Repeating the same value is a no-op.
    assert!(!app.set_secondary_sub_follow_primary(true).1.changed);
    // Gap steps push the stacked position with an OSD and persist the gap.
    let (gap_out, _) = app.step_secondary_sub_gap(1);
    assert_eq!(gap_out.osd.as_deref(), Some("副字幕间距 · 11%"));
    assert_eq!(app.effective_secondary_sub_pos(), 89);
    assert_eq!(app.playback.session().state().secondary_sub_pos, 89);
    assert_eq!(Settings::load_from(&settings_file).secondary_sub_gap, 11);
    // Moving the primary subtitle carries the stacked secondary subtitle.
    let (move_out, _) = app.step_sub_pos(-5);
    assert_eq!(move_out.osd.as_deref(), Some("字幕位置 · 95%"));
    assert_eq!(app.effective_secondary_sub_pos(), 84);
    assert_eq!(app.playback.session().state().secondary_sub_pos, 84);
    // Titlebar clearance does not break the stack; the hidden independent
    // position step announces its new value but keeps the stacked position.
    assert!(app.set_secondary_subtitle_clearance(4).osd.is_none());
    assert_eq!(app.effective_secondary_sub_pos(), 84);
    assert_eq!(app.playback.session().state().secondary_sub_pos, 84);
    let (hidden_step, _) = app.step_secondary_sub_pos(5);
    assert_eq!(hidden_step.osd.as_deref(), Some("副字幕位置 · 5%"));
    assert_eq!(app.settings().secondary_sub_pos, 5);
    assert_eq!(app.playback.session().state().secondary_sub_pos, 84);
    // Turning following off restores independent position + clearance and `AssOverride::No`.
    let (unfollow, _) = app.set_secondary_sub_follow_primary(false);
    assert!(unfollow.osd.is_none());
    assert_eq!(app.effective_secondary_sub_pos(), 9);
    assert_eq!(app.playback.session().state().secondary_sub_pos, 9);
    assert_eq!(
        app.session_settings().sub_ass_override,
        iris_core::settings::AssOverride::No
    );
    assert_eq!(
        app.playback.session().commands.last().map(String::as_str),
        Some("SetSubStyle(No)")
    );
    // Clearing the current media's primary subtitle slot does not mutate persisted `sub_visible`.
    assert!(app.settings().sub_visible);
    let clear_primary = app.playback_mut().clear_primary_subtitle();
    assert_eq!(clear_primary.osd.as_deref(), Some("主字幕已关闭"));
    assert!(app.settings().sub_visible);
    assert!(Settings::load_from(&settings_file).sub_visible);
    // With the primary near the top, a larger gap pins the stacked slot at 0.
    let _ = app.set_secondary_sub_follow_primary(true);
    assert_eq!(app.effective_secondary_sub_pos(), 84);
    let _ = app.step_sub_pos(-90);
    assert_eq!(app.settings().sub_pos, 5);
    assert_eq!(app.effective_secondary_sub_pos(), 0);
    assert_eq!(app.playback.session().state().secondary_sub_pos, 0);
    // Restore the stock layout for the remainder of the test.
    let _ = app.set_secondary_sub_follow_primary(false);
    let _ = app.set_secondary_subtitle_clearance(0);
    let _ = app.reset_secondary_sub_pos();
    let _ = app.reset_secondary_sub_gap();
    let _ = app.reset_sub_pos();
    assert_eq!(app.settings().sub_pos, 100);
    assert_eq!(app.settings().secondary_sub_pos, 0);
    assert_eq!(app.settings().secondary_sub_gap, 10);
    assert_eq!(app.playback.session().state().secondary_sub_pos, 0);
    assert_eq!(Settings::load_from(&settings_file).secondary_sub_gap, 10);

    let (next_sort, _) = app.cycle_sort();
    assert_eq!(
        Some((app.settings().sort_by, app.settings().sort_order)),
        next_sort
    );
    let (_, now_fav) = app.toggle_current_favorite().unwrap();
    assert!(now_fav);

    // 3. `ResetAppearance` restores Graphite defaults and keeps `WindowSession` healthy.
    let _ = app.set_theme_id("oled").expect("built-in theme");
    let _ = app.workbench_mut().set_window_frame(WindowFrame::Frameless);
    let _ = app.workbench_mut().set_dock_style(DockStyle::Floating);
    let _ = app.workbench_mut().set_osd_anchor(OsdAnchor::BottomCenter);
    let _ = app.workbench_mut().toggle_always_on_top();
    let _ = app.workbench_mut().step_ui_size(1);
    let _ = app.workbench_mut().set_ui_font("Inter");
    let _ = app.workbench_mut().set_mono_font("Fira Code");
    assert_eq!(app.effective_shell_config().dock_style, DockStyle::Floating);
    assert_eq!(app.settings().osd_anchor, OsdAnchor::BottomCenter);

    let reset = app.reset_appearance(now);
    assert!(reset.workbench.theme_changed);
    assert!(reset.workbench.layout_changed);
    assert_eq!(reset.workbench.always_on_top_changed, Some(false));
    assert_eq!(app.settings().theme_id, "graphite");
    assert_eq!(app.settings().window_frame, WindowFrame::Standard);
    assert_eq!(app.settings().dock_style, DockStyle::Standard);
    assert_eq!(app.settings().osd_anchor, OsdAnchor::TopCenter);
    assert!(!app.settings().always_on_top_mode.should_pin(false));
    assert_eq!(app.settings().ui_size, UiSize::Standard);
    assert!(app.settings().ui_font.is_empty());
    assert!(app.settings().mono_font.is_empty());
    assert!(app.active_plugin_theme().is_none());

    // 4. Devtools diagnostic snapshots reflect live domain state accurately.
    #[cfg(any(debug_assertions, feature = "devtools"))]
    {
        let applied_filter = app.debug_apply_filter("favorites");
        let st_snap = app.debug_state_snapshot();
        let ui_snap = app.debug_ui_snapshot();
        assert_eq!(st_snap.filter, applied_filter);
        assert!(st_snap.favorite);
        assert_eq!(ui_snap.theme_id, "graphite");
        assert!(!ui_snap.directory_open);
        assert_eq!(ui_snap.window_frame, WindowFrame::Standard);
        assert_eq!(ui_snap.dock_style, DockStyle::Standard);
    }

    // 5. Two-phase shutdown coordinator enforces `VideoSurface` drop strictly BEFORE `Session::shutdown()`
    // while persisting `Store` progress and `settings.conf` first.
    let session = app.playback.session_mut();
    session.state.paused = false;
    session.state.ended = false;
    session.commands.clear();
    let mut coord = WindowShutdownCoordinator::default();
    let run_window_shutdown = |coord: &mut WindowShutdownCoordinator,
                               app: &mut AppModel<MockAppSession>| {
        app.shutdown_with_coordinator_and_persist(
            coord,
            Some(WindowStateSnapshot {
                normal_origin: Some((-1600.0, 90.0)),
                normal_size: Some((1520.0, 940.0)),
                maximized: true,
                fullscreen: false,
            }),
            true,
            || trace.borrow_mut().push("sleep_preventer_off"),
            || trace.borrow_mut().push("media_keys_drop"),
            || trace.borrow_mut().push("video_surface_drop"),
        )
    };

    assert!(run_window_shutdown(&mut coord, &mut app));
    // Re-entrant quit / Drop invocations are strict no-ops.
    assert!(!run_window_shutdown(&mut coord, &mut app));
    assert_eq!(app.playback.session().commands, ["SetPaused(true)"]);
    assert!(
        app.plugins()
            .window()
            .review_package(dir.join("post-shutdown.irisplugin"))
            .is_err(),
        "WindowSession and PluginHost reject new requests after Phase-1 shutdown"
    );
    assert_eq!(app.playback.session().shutdown_count.get(), 1);
    assert_eq!(
        *trace.borrow(),
        vec![
            "sleep_preventer_off",
            "media_keys_drop",
            "video_surface_drop",
            "session_shutdown",
        ]
    );

    // Verify `Store` flushed playback progress to `records.tsv` and `settings.conf` persisted state.
    let reloaded_store = Store::load_from_dir(&records_file);
    assert!(reloaded_store.is_favorite(&MediaUri::Local(media_file.clone())));
    assert!(reloaded_store.resume_path(&media_file) > 60.0);

    let disk_settings = Settings::load_from(&settings_file);
    assert_eq!(disk_settings.theme_id, "graphite");
    assert_eq!(disk_settings.volume, Some(72.0));
    assert_eq!(disk_settings.speed, Some(1.25));
    assert_eq!(disk_settings.window_width, Some(1520.0));
    assert_eq!(disk_settings.window_height, Some(940.0));
    assert_eq!(disk_settings.window_x, Some(-1600.0));
    assert_eq!(disk_settings.window_y, Some(90.0));
    assert!(disk_settings.window_maximized);
    assert!(!disk_settings.window_fullscreen);
}

#[test]
fn shutdown_persists_fullscreen_and_respects_disabled_remember_window_size() {
    let dir = TempAppDir::new("window-mode-shutdown");
    let (mut app, settings_file, _, _) = build_test_app_model(&dir);

    // Fullscreen takes precedence over maximized on shutdown persistence.
    app.persist_shutdown_state(Some(WindowStateSnapshot {
        normal_origin: Some((180.0, 110.0)),
        normal_size: Some((1400.0, 820.0)),
        maximized: true,
        fullscreen: true,
    }));
    let saved = Settings::load_from(&settings_file);
    assert_eq!(saved.window_x, Some(180.0));
    assert_eq!(saved.window_y, Some(110.0));
    assert_eq!(saved.window_width, Some(1400.0));
    assert_eq!(saved.window_height, Some(820.0));
    assert!(saved.window_fullscreen);
    assert!(!saved.window_maximized);

    // Turning off `remember_window_size` prevents later shutdowns from mutating window geometry.
    assert!(app.workbench_mut().set_remember_window_size(false).changed);
    app.shutdown_plugins();
    app.persist_shutdown_state(Some(WindowStateSnapshot {
        normal_origin: Some((0.0, 0.0)),
        normal_size: Some((900.0, 600.0)),
        maximized: false,
        fullscreen: false,
    }));
    let after_disabled = Settings::load_from(&settings_file);
    assert!(!after_disabled.remember_window_size);
    assert_eq!(after_disabled.window_width, Some(1400.0));
    assert_eq!(after_disabled.window_x, Some(180.0));
    assert!(after_disabled.window_fullscreen);
}

#[test]
fn plugin_modal_async_submit_debounces_and_clears_on_error_or_cancel() {
    let mut modal_state = PluginModalState::default();
    let mut raw = BTreeMap::new();
    raw.insert("url".into(), "https://nas.local:5006".into());
    raw.insert("pass".into(), "bad-pass".into());
    raw.insert("ro".into(), "true".into());

    let vals = modal_state
        .begin_submit(1, raw.clone())
        .expect("first submit proceeds");
    assert_eq!(
        vals.get("url").map(String::as_str),
        Some("https://nas.local:5006")
    );
    assert!(
        modal_state.begin_submit(1, raw.clone()).is_none(),
        "duplicate submit while in-flight must be debounced"
    );

    modal_state.fail_submission_for(1, None);
    assert!(
        modal_state.begin_submit(1, raw).is_some(),
        "retry proceeds after validation error clears in-flight state"
    );
    modal_state.fail_submission_for(1, Some("验证失败"));
    modal_state.on_edit();
    assert!(!modal_state.is_submitting(1));
    assert!(modal_state.error().is_none());

    modal_state.on_cancel();
    assert!(modal_state.take_focus_pending());
}

#[test]
fn stream_meta_playlist_search_scoped_guards_and_consent_isolation_contracts() {
    // 1. ActiveStreamMeta source/plugin matching
    let meta = ActiveStreamMeta {
        resolved_child: None,
        folder_id: None,
        details: None,
        plugin_id: Some("plugin.demo".into()),
        source_id: Some("srv-a".into()),
        entry_id: Some("ep-1".into()),
        variants: vec![StreamVariant {
            id: "1080p".into(),
            label: "1080P".into(),
        }],
        active_variant: Some("1080p".into()),
    };
    assert!(!meta.matches_source(Some("plugin.other"), None));
    assert!(!meta.matches_source(Some("plugin.demo"), Some("srv-b")));
    assert!(meta.matches_source(Some("plugin.demo"), Some("srv-a")));
    assert!(meta.matches_source(Some("plugin.demo"), None));
    assert!(meta.matches_source(None, None));

    // 2. Plugin playlist resolution & stepping (cross-platform temp path)
    let playlist = vec![
        PlaylistEntry {
            details: None,
            variants: Vec::new(),
            source_id: "recommend".into(),
            entry_id: "ugc:BV1xx:101".into(),
            title: "P1".into(),
            kind: None,
            duration: None,
            subtitle: None,
        },
        PlaylistEntry {
            details: None,
            variants: Vec::new(),
            source_id: "recommend".into(),
            entry_id: "ugc:BV1xx:102".into(),
            title: "P2".into(),
            kind: None,
            duration: None,
            subtitle: None,
        },
        PlaylistEntry {
            details: None,
            variants: Vec::new(),
            source_id: "recommend".into(),
            entry_id: "ugc:BV1xx:103".into(),
            title: "P3".into(),
            kind: None,
            duration: None,
            subtitle: None,
        },
    ];
    let private_uri = MediaUri::HttpUrl("https://plugin.invalid/private".into());
    // A child can change only the source, retaining the parent's entry id.
    let mut child = playlist[0].clone();
    child.source_id = "album".into();
    assert_eq!(
        resolve_playlist_current(
            &[playlist[0].clone(), child],
            Some("album"),
            None,
            Some(("recommend", "ugc:BV1xx:101")),
        ),
        Some(1)
    );
    let cur_p2 =
        resolve_playlist_current(&playlist, Some("recommend"), Some("ugc:BV1xx:102"), None);
    assert_eq!(
        find_plugin_playlist_index(
            &playlist,
            "community.bilibili",
            Some("community.bilibili"),
            cur_p2,
            Some(&private_uri),
        ),
        Some(1)
    );
    let parent_uri = MediaUri::Plugin {
        plugin_id: "community.bilibili".into(),
        source_id: "recommend".into(),
        entry_id: "BV1xx".into(),
    };
    let cur_p1 = resolve_playlist_current(&playlist, None, None, Some(("recommend", "BV1xx")));
    assert_eq!(
        find_plugin_playlist_index(
            &playlist,
            "community.bilibili",
            Some("community.bilibili"),
            cur_p1,
            Some(&parent_uri),
        ),
        Some(0)
    );
    let local_uri = MediaUri::Local(std::env::temp_dir().join("movie.mp4"));
    assert_eq!(
        find_plugin_playlist_index(
            &playlist,
            "community.bilibili",
            None,
            cur_p1,
            Some(&local_uri),
        ),
        None
    );

    // 3. Remote search query & scoped-release guards
    assert_eq!(remote_search_query(false, "anime"), None);
    assert_eq!(remote_search_query(true, "   \t\n "), None);
    assert_eq!(
        remote_search_query(true, "  eva 1080p "),
        Some("eva 1080p".into())
    );
    assert!(!should_suppress_playback_error_toast(false, false));
    assert!(should_suppress_playback_error_toast(true, false));
    assert!(should_suppress_playback_error_toast(false, true));
    assert!(should_record_progress(true, false));
    assert!(!should_record_progress(false, false));
    assert!(!should_record_progress(true, true));

    // 4. Stacked consent busy tracking & owner-scoped modal submitting clear
    let mut consent_busy = BTreeSet::new();
    consent_busy.insert(Id(1));
    consent_busy.insert(Id(2));
    consent_busy.remove(&Id(1));
    assert!(consent_busy.contains(&Id(2)));

    let mut modal_state = PluginModalState::default();
    assert!(modal_state.begin_submit(1, BTreeMap::new()).is_some());
    assert!(!modal_state.fail_submission_for(2, None));
    assert!(modal_state.is_submitting(1));
    assert!(modal_state.fail_submission_for(1, None));
    assert!(!modal_state.is_submitting(1));

    // 5. GPU reset recovery generation fencing & restored-vid skip
    assert!(crate::should_recover_after_gpu_reset(
        4,
        4,
        Some(Kind::Photo),
        true,
        true
    ));
    assert!(!crate::should_recover_after_gpu_reset(
        4,
        4,
        Some(Kind::Video),
        true,
        true
    ));
    assert!(crate::should_recover_after_gpu_reset(
        4,
        4,
        Some(Kind::Video),
        false,
        true
    ));
    assert!(crate::should_recover_after_gpu_reset(
        4,
        4,
        Some(Kind::Video),
        true,
        false
    ));
    assert!(!crate::should_recover_after_gpu_reset(
        4,
        5,
        Some(Kind::Video),
        false,
        false
    ));
}

#[test]
fn untitled_plugin_media_uses_display_locale_without_inventing_source_metadata() {
    use iris_core::locale::UiLocale;

    let dir = TempAppDir::new("plugin-display-title");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let session = app.playback.session_mut();
    session.local_path = None;
    session.has_scoped = true;
    session.title = None;
    for (locale, expected) in [
        (UiLocale::En, "Plugin Media"),
        (UiLocale::ZhHans, "插件媒体"),
    ] {
        app.playback.set_locale(locale);
        assert_eq!(app.playback_view().current_title(), Some(expected));
        assert_eq!(
            crate::playback::compute_now_playing(app.playback_view())
                .unwrap()
                .title,
            expected
        );
        assert_eq!(app.playback_view().source_title(), None);
    }
    app.playback.session_mut().title = Some("Plugin Media".into());
    assert_eq!(app.playback_view().current_title(), Some("Plugin Media"));
    assert_eq!(app.playback_view().source_title(), Some("Plugin Media"));
    app.shutdown_plugins();
}

#[test]
fn while_playing_pin_tracks_the_target_in_snapshots_and_workspace_changes() {
    use iris_core::settings::AlwaysOnTopMode;

    let dir = TempAppDir::new("playback-pin");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let now = Instant::now();
    app.workbench
        .set_always_on_top_mode(AlwaysOnTopMode::WhilePlaying);
    app.process_session_updates(vec![SessionEvent::Paused(true)], false, now);
    app.broadcast_plugin_workspace_changed(now);

    for (event, pinned, changed) in [
        (SessionEvent::Paused(false), true, true),
        (SessionEvent::Paused(false), true, false),
        (SessionEvent::Paused(true), false, true),
        (SessionEvent::Paused(false), true, true),
        (SessionEvent::Ended(true), false, true),
    ] {
        let report = app.process_session_updates(vec![event], false, now);
        if changed {
            assert!(report.changes.affects_plugin_state());
        }
        app.broadcast_plugin_state_changed(now);
        let snapshot = app
            .plugins
            .playback_snapshot(app.playback.session(), app.catalog.store());
        assert_eq!(app.always_on_top_target(), pinned);
        assert_eq!(snapshot.always_on_top, pinned);
        #[cfg(any(debug_assertions, feature = "devtools"))]
        assert_eq!(app.debug_ui_snapshot().always_on_top, pinned);
        assert_eq!(app.plugins.is_workspace_event_dirty(), changed);
        app.broadcast_plugin_workspace_changed(now);
        assert!(!app.plugins.is_workspace_event_dirty());
    }
}

#[test]
fn locale_preference_resolves_and_propagates_across_controllers() {
    use iris_core::locale::{AppLocale, UiLocale};

    let dir = TempAppDir::new("locale");
    let (mut app, _, _, _) = build_test_app_model(&dir);

    assert_eq!(app.settings().locale, AppLocale::System);
    assert_eq!(app.ui_locale(Some("zh-Hans-CN")), UiLocale::ZhHans);
    assert_eq!(app.ui_locale(Some("en-US")), UiLocale::En);
    assert_eq!(app.ui_locale(None), UiLocale::En);

    // System tag = en-US switches all controllers to English.
    assert_eq!(
        app.set_system_locale_tag(Some("en-US".into())),
        UiLocale::En
    );
    assert_eq!(app.active_ui_locale(), UiLocale::En);
    assert_eq!(app.playback().locale(), UiLocale::En);
    assert_eq!(app.catalog().locale(), UiLocale::En);
    assert_eq!(app.plugins().locale(), UiLocale::En);
    assert_eq!(app.workbench().resolved_locale(), UiLocale::En);

    assert_eq!(
        app.playback_mut().set_speed(1.5).osd.as_deref(),
        Some("Speed · 1.50×")
    );
    assert_eq!(app.catalog().sidebar_header_title(), "Local Folder");

    // Explicit ZhHans overrides en-US system tag and marks locale_changed.
    let changes = app.set_locale(AppLocale::ZhHans).expect("locale changed");
    assert!(changes.changed && changes.locale_changed);
    assert_eq!(app.active_ui_locale(), UiLocale::ZhHans);
    assert_eq!(
        app.playback_mut().set_speed(1.5).osd.as_deref(),
        Some("倍速 · 1.50×")
    );
    assert_eq!(app.catalog().sidebar_header_title(), "本地目录");
    assert!(app.set_locale(AppLocale::ZhHans).is_none());
}

fn review_and_approve(app: &mut AppModel<MockAppSession>, path: PathBuf, label: &str) {
    let _ = app.review_plugin_package(path);
    app.poll_plugins_until(label, |app| app.plugins().review_summary().is_some());
    let _ = app.approve_host_consent();
}

fn install_plugin_with_grants(
    app: &mut AppModel<MockAppSession>,
    dir: &TempAppDir,
    plugin_id: &str,
    zip_bytes: &[u8],
    grants: BTreeSet<Capability>,
) {
    let pkg = dir.join(&format!("{plugin_id}.irisplugin"));
    std::fs::write(&pkg, zip_bytes).unwrap();
    let _ = app.review_plugin_package(pkg);
    app.poll_plugins_until("review summary ready", |app| {
        app.plugins()
            .review_summary()
            .is_some_and(|r| r.manifest.id == plugin_id)
    });
    let review_id = app.plugins().review_summary().unwrap().id;
    app.plugins()
        .window()
        .approve_review(review_id, grants, false)
        .expect("approve review");
    app.poll_plugins_until("plugin installed", |app| {
        !app.plugins().has_host_consent()
            && app.plugins().list().iter().any(|p| {
                p.id == plugin_id && matches!(p.status, PluginStatus::Dormant | PluginStatus::Ready)
            })
    });
    if !app.plugins().window().is_ready(plugin_id) {
        let _ = app.activate_plugin(plugin_id);
    }
    app.poll_plugins_until("plugin ready", |app| {
        !app.plugins().has_host_consent()
            && app.plugins().window().is_ready(plugin_id)
            && app
                .plugins()
                .list()
                .iter()
                .any(|p| p.id == plugin_id && p.status == PluginStatus::Ready)
    });
}

fn install_slow_source(app: &mut AppModel<MockAppSession>, dir: &TempAppDir) -> &'static str {
    let pid = "demo.slow-source";
    // Acknowledge requests without completing them, as a remote resolver would.
    let wat = build_routed_wat(&[], r#"{"ok":[]}"#);
    let zip = package_zip(pid, &[Capability::MediaSource], &[], &[], None, &wat);
    install_plugin_with_grants(
        app,
        dir,
        pid,
        &zip,
        BTreeSet::from([Capability::MediaSource]),
    );
    pid
}

#[test]
fn pending_directory_play_suppresses_only_the_same_row_and_start() {
    use crate::plugins::PluginSideEffect;
    use iris_api::v2::source::PlaybackStart::{Beginning, Resume};
    let dir = TempAppDir::new("slow-source");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let pid = install_slow_source(&mut app, &dir);
    let installation = app.plugins().plugin_identity(pid).unwrap().0.to_owned();
    let visits = &mut app.plugins_mut().catalog_visits;
    let visit_id = visits.open_visit(crate::NewCatalogVisit {
        plugin_id: pid.into(),
        provider_installation_id: installation.clone(),
        source_id: "course".into(),
        ..Default::default()
    });
    let page = visits.visit(visit_id).unwrap().page_generation();
    let row = serde_json::from_str(r#"{"id":"lesson","name":"Lesson","kind":"video"}"#).unwrap();
    visits.apply_page(visit_id, page, None, vec![row], None);
    let target = crate::CatalogEntryTarget {
        visit_id,
        page_generation: visits.visit(visit_id).unwrap().page_generation(),
        key: crate::CatalogEntryKey::new(installation, "course", "lesson"),
    };
    let now = Instant::now();
    let mut submit = |start| {
        app.resolve_visit_entry(&target, Some(start), now)
            .map(|out| {
                out.effects
                    .into_iter()
                    .find_map(|effect| match effect {
                        PluginSideEffect::ScheduleResolveTimeout { request_id, .. } => {
                            Some(request_id)
                        }
                        _ => None,
                    })
                    .expect("one pending resolver")
            })
    };
    let first = submit(Resume).unwrap();
    assert_eq!(submit(Resume), None);
    let replacement = submit(Beginning).unwrap();
    assert_ne!(first, replacement);
    assert_eq!(submit(Beginning), None);
    app.cancel_in_flight_media_loads();
    assert!(!app.plugins().has_pending_resolve());
    assert!(
        app.resolve_visit_entry(&target, Some(Beginning), now)
            .is_some()
    );
}

#[test]
fn theme_layout_is_only_a_suggestion_with_permission_denial_and_reset_appearance() {
    let dir = TempAppDir::new("theme-chrome");
    let (mut app, settings_file, _, _) = build_test_app_model(&dir);
    let now = Instant::now();
    let empty_reply = command_reply(Vec::new());
    let noop_wat = build_routed_wat(&[], &empty_reply);

    let floating_zip = package_zip(
        "demo.floating-theme",
        &[Capability::UiTheme],
        &[],
        &[],
        Some(UiThemeSpec {
            name: Some("Floating Amber".into()),
            accent: Some("#E89B42".into()),
            ..Default::default()
        }),
        &noop_wat,
    );
    let plain_zip = package_zip(
        "demo.plain-theme",
        &[Capability::UiTheme],
        &[],
        &[],
        Some(UiThemeSpec {
            name: Some("Plain Studio".into()),
            accent: Some("#4F86F7".into()),
            ..Default::default()
        }),
        &noop_wat,
    );
    let denied_zip = package_zip(
        "demo.denied-theme",
        &[Capability::UiTheme],
        &[],
        &[],
        Some(UiThemeSpec {
            name: Some("Ungranted Theme".into()),
            accent: Some("#D946EF".into()),
            ..Default::default()
        }),
        &noop_wat,
    );

    install_plugin_with_grants(
        &mut app,
        &dir,
        "demo.floating-theme",
        &floating_zip,
        BTreeSet::from([Capability::UiTheme]),
    );
    install_plugin_with_grants(
        &mut app,
        &dir,
        "demo.plain-theme",
        &plain_zip,
        BTreeSet::from([Capability::UiTheme]),
    );
    install_plugin_with_grants(
        &mut app,
        &dir,
        "demo.denied-theme",
        &denied_zip,
        BTreeSet::new(),
    );

    // 1. Settings UI helper lists ONLY enabled plugins that provide a theme AND have `UiTheme` grant.
    let selectable_ids: Vec<String> = app
        .plugins()
        .selectable_plugin_themes()
        .into_iter()
        .map(|o| o.plugin_id)
        .collect();
    assert!(selectable_ids.contains(&"demo.floating-theme".to_owned()));
    assert!(selectable_ids.contains(&"demo.plain-theme".to_owned()));
    assert!(!selectable_ids.contains(&"demo.denied-theme".to_owned()));
    assert_eq!(
        app.plugin_theme_status("demo.denied-theme"),
        PluginThemeStatus::PermissionDenied
    );

    // 2. Themes never change the window structure: the effective frame + dock always follow user settings.
    let wb = app
        .set_theme_id("plugin:demo.floating-theme")
        .expect("granted theme switch succeeds");
    assert!(wb.theme_changed && wb.layout_changed);
    assert_eq!(
        app.active_plugin_theme_name().as_deref(),
        Some("Floating Amber")
    );
    let shell = app.effective_shell_config();
    assert_eq!(shell.frame, WindowFrame::Standard);
    assert_eq!(shell.dock_style, DockStyle::Standard);

    let _ = app.workbench_mut().set_dock_style(DockStyle::Floating);
    assert_eq!(app.effective_shell_config().dock_style, DockStyle::Floating);
    let _ = app.workbench_mut().set_window_frame(WindowFrame::Frameless);
    assert_eq!(app.effective_shell_config().frame, WindowFrame::Frameless);

    app.set_theme_id("plugin:demo.plain-theme")
        .expect("plain theme switch succeeds");
    assert_eq!(app.effective_shell_config().frame, WindowFrame::Frameless);
    assert_eq!(app.effective_shell_config().dock_style, DockStyle::Floating);

    // 3. Switching to an ungranted `UiTheme` plugin fails with `Denied`, preserving previous `theme_id`!
    app.set_theme_id("plugin:demo.floating-theme")
        .expect("switch back to floating theme");
    let err = app
        .set_theme_id("plugin:demo.denied-theme")
        .expect_err("ungranted UiTheme plugin must be rejected with Denied");
    assert_eq!(err.code, ErrorCode::Denied);
    assert!(!err.message.trim().is_empty());
    assert_eq!(app.settings().theme_id, "plugin:demo.floating-theme");
    assert_eq!(
        Settings::load_from(&settings_file).theme_id,
        "plugin:demo.floating-theme"
    );

    // 4. `reset_appearance` disables UiTheme plugins, clears active plugin theme immediately,
    // and resets all appearance fields cleanly.
    let _ = app.workbench_mut().set_dock_style(DockStyle::Floating);
    let _ = app.workbench_mut().set_osd_anchor(OsdAnchor::TopLeft);
    let _ = app.workbench_mut().toggle_always_on_top();
    let _ = app.workbench_mut().step_ui_size(1);
    let _ = app.workbench_mut().set_ui_font("Noto Sans");
    let _ = app.workbench_mut().set_mono_font("JetBrains Mono");

    let reset = app.reset_appearance(now);
    assert!(
        reset
            .cleared_sidebar_plugins
            .contains(&"demo.floating-theme".to_owned())
    );
    assert!(app.active_plugin_theme().is_none());
    assert_eq!(app.settings().theme_id, "graphite");
    assert_eq!(app.settings().window_frame, WindowFrame::Standard);
    assert_eq!(app.settings().dock_style, DockStyle::Standard);
    assert_eq!(app.settings().osd_anchor, OsdAnchor::TopCenter);
    assert!(!app.settings().always_on_top_mode.should_pin(false));
    assert_eq!(app.settings().ui_size, UiSize::Standard);
    assert!(app.settings().ui_font.is_empty());
    assert!(app.settings().mono_font.is_empty());
    assert_eq!(reset.workbench.always_on_top_changed, Some(false));

    app.shutdown_plugins();
}

#[test]
fn sidebar_has_two_pages_and_cycling_toggles_between_them() {
    let dir = TempAppDir::new("sidebar-tabs");
    let (mut app, _, _, _) = build_test_app_model(&dir);

    assert_eq!(app.catalog().sidebar_mode(), SidebarMode::Browse);
    assert_eq!(
        app.catalog_mut().cycle_sidebar_mode(),
        SidebarMode::Playlist
    );
    assert_eq!(app.catalog_mut().cycle_sidebar_mode(), SidebarMode::Browse);
    app.catalog_mut().set_sidebar_mode(SidebarMode::Playlist);
    assert_eq!(app.catalog().sidebar_mode(), SidebarMode::Playlist);
}

#[test]
fn exclusive_plugin_preset_owns_the_sidebar_until_left() {
    let dir = TempAppDir::new("sidebar-exclusive");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let empty_reply = command_reply(Vec::new());
    let panel = |title: &str| {
        Some(Box::new(SidebarPanel {
            title: title.into(),
            sections: Vec::new(),
            timer: None,
        }))
    };
    let show = |id: &str| command_spec(id, "Show");

    // The owner publishes its panel plus an exclusive preset; a second plugin shows its own panel + plain preset.
    let exclusive = |on: bool| iris_api::PresetSpec {
        name: if on { "Binge" } else { "Plain" }.into(),
        description: None,
        icon: None,
        layout: Some(iris_api::PresetLayoutSpec {
            sidebar_mode: Some(iris_api::v2::SidebarTab::Browse),
            exclusive_sidebar: Some(on),
            ..Default::default()
        }),
        playback: None,
        open_source_id: None,
    };
    let owner_reply = command_reply(vec![
        HostCommand::SetSidebar {
            panel: panel("Owner"),
        },
        HostCommand::SetPreset {
            preset: Some(Box::new(exclusive(true))),
        },
    ]);
    let other_reply = command_reply(vec![
        HostCommand::SetSidebar {
            panel: panel("Other"),
        },
        HostCommand::SetPreset {
            preset: Some(Box::new(exclusive(false))),
        },
    ]);
    for (id, reply) in [("demo.owner", &owner_reply), ("demo.other", &other_reply)] {
        let wat = build_routed_wat(&[(b"show_pnl", reply)], &empty_reply);
        let zip = package_zip(
            id,
            &[Capability::UiSidebar],
            &[show("show_pnl")],
            &[],
            None,
            &wat,
        );
        install_plugin_with_grants(
            &mut app,
            &dir,
            id,
            &zip,
            BTreeSet::from([Capability::UiSidebar]),
        );
        let _ = app.invoke_plugin_command(id, "show_pnl", Instant::now());
    }
    let binge = iris_core::preset::plugin_preset_id("demo.owner");
    let plain = iris_core::preset::plugin_preset_id("demo.other");
    app.poll_plugins_until("both panels and the presets published", |app| {
        app.plugins().window().sidebar_panels().len() == 2
            && app.find_preset(&binge).is_some()
            && app.find_preset(&plain).is_some()
    });
    app.catalog_mut().set_sidebar_mode(SidebarMode::Playlist);
    assert_eq!(app.exclusive_sidebar_plugin(), None);

    // A preset without the flag keeps the normal sidebar.
    let _ = app.switch_preset(&plain, None, Instant::now()).unwrap();
    assert_eq!(app.exclusive_sidebar_plugin(), None);
    assert!(app.plugin_surface_visible("demo.other"));

    // The exclusive preset keeps both pages but hides other plugins.
    app.catalog_mut().set_sidebar_mode(SidebarMode::Playlist);
    let _ = app.switch_preset(&binge, None, Instant::now()).unwrap();
    assert_eq!(app.exclusive_sidebar_plugin(), Some("demo.owner"));
    assert!(app.plugin_surface_visible("demo.owner"));
    assert!(!app.plugin_surface_visible("demo.other"));
    app.catalog_mut().set_sidebar_mode(SidebarMode::Playlist);
    assert_eq!(app.catalog().sidebar_mode(), SidebarMode::Playlist);
    assert_eq!(app.catalog_mut().cycle_sidebar_mode(), SidebarMode::Browse);

    // Leaving the preset gives the sidebar back.
    let _ = app.switch_preset("default", None, Instant::now()).unwrap();
    assert_eq!(app.exclusive_sidebar_plugin(), None);
    assert!(app.plugin_surface_visible("demo.other"));

    app.shutdown_plugins();
}

#[test]
fn play_queue_eof_auto_advances_across_orders_while_preserving_loop_file_and_single_file_policy() {
    let sequential = EofOutcome::SaveAndStepNext {
        wrap: false,
        shuffle: false,
    };
    let repeat_all = EofOutcome::SaveAndStepNext {
        wrap: true,
        shuffle: false,
    };
    let shuffled_step = EofOutcome::SaveAndStepNext {
        wrap: true,
        shuffle: true,
    };

    let dir = TempAppDir::new("queue-eof");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let now = Instant::now();

    let t1 = dir.join("track-01.mp4");
    let t2 = dir.join("track-02.mp4");
    let t3 = dir.join("track-03.mp4");
    let standalone = dir.join("standalone.mp4");
    for path in [&t1, &t2, &t3, &standalone] {
        std::fs::write(path, b"stub").unwrap();
    }

    let u1 = MediaUri::Local(t1.clone());
    let u2 = MediaUri::Local(t2.clone());
    let u3 = MediaUri::Local(t3.clone());
    assert!(app.push_queue_item(QueueItem::new(u1.clone(), "Track 1", Kind::Video)));
    assert!(app.push_queue_item(QueueItem::new(u2.clone(), "Track 2", Kind::Video)));
    assert!(app.push_queue_item(QueueItem::new(u3.clone(), "Track 3", Kind::Video)));

    let fire_eof = |app: &mut AppModel<MockAppSession>, path: &Path, loop_file: bool| {
        let sess = app.playback.session_mut();
        sess.local_path = Some(path.to_path_buf());
        sess.loaded = true;
        sess.state.duration = 120.0;
        sess.state.ended = false;
        sess.state.loop_file = loop_file;
        app.process_session_updates(vec![SessionEvent::Ended(true)], false, now)
            .eof_outcome
    };

    // A source Next begins a temporary interruption. Clicking a manual row
    // instead commits to the full queue, including the last item (#347).
    app.playback.session_mut().local_path = Some(standalone.clone());
    assert!(matches!(
        app.step_media(1, false, now),
        StepAction::OpenMediaUri { .. }
    ));
    assert!(app.catalog.queue_return_anchor().is_some());
    app.select_manual_queue();
    assert!(app.catalog.queue_return_anchor().is_none());

    // Default setting is `OnEof::Pause`, yet playing inside a non-empty PlayQueue must
    // auto-advance instead of halting on Track 1.
    assert_eq!(app.settings().on_eof, OnEof::Pause);
    assert_eq!(app.catalog().queue_order(), QueueOrder::Sequential);
    assert_eq!(fire_eof(&mut app, &t1, false), sequential);
    assert!(matches!(
        app.step_media_with_mode(1, false, false, now),
        StepAction::OpenMediaUri { uri, .. } if uri == u2
    ));
    assert_eq!(fire_eof(&mut app, &t2, false), sequential);
    assert!(matches!(
        app.step_media_with_mode(1, false, false, now),
        StepAction::OpenMediaUri { uri, .. } if uri == u3
    ));
    assert_eq!(fire_eof(&mut app, &t3, false), sequential);
    assert!(matches!(
        app.step_media_with_mode(1, false, false, now),
        StepAction::EndOfQueue
    ));

    // `RepeatAll` wraps from the last queued item back to Track 1 on EOF.
    app.set_queue_order(QueueOrder::RepeatAll);
    assert_eq!(fire_eof(&mut app, &t3, false), repeat_all);
    assert!(matches!(
        app.step_media_with_mode(1, true, false, now),
        StepAction::OpenMediaUri { uri, .. } if uri == u1
    ));

    // `Shuffle` is continuous shuffle-repeat: visits every queued item once per round, then
    // re-seeds a fresh round avoiding immediate back-to-back repeat across round boundaries.
    app.set_queue_order(QueueOrder::Shuffle);
    let first_shuffle = app
        .catalog()
        .queue()
        .first_for_step(1)
        .expect("non-empty shuffled queue")
        .uri
        .clone();
    let mut visited = vec![first_shuffle.clone()];
    let mut cur_path = first_shuffle
        .as_local_path()
        .expect("local queue item")
        .to_path_buf();
    for _ in 0..2 {
        assert_eq!(fire_eof(&mut app, &cur_path, false), shuffled_step);
        match app.step_media_with_mode(1, true, true, now) {
            StepAction::OpenMediaUri { uri, .. } => {
                cur_path = uri.as_local_path().expect("local queue item").to_path_buf();
                visited.push(uri);
            }
            other => panic!("expected next shuffled queue item, got {other:?}"),
        }
    }
    let unique: BTreeSet<String> = visited.iter().map(MediaUri::to_uri_string).collect();
    assert_eq!(unique.len(), 3);
    let round1_last = visited.last().unwrap().clone();
    // Crossing the round boundary re-seeds and visits a full round 2 with no immediate repeat.
    let mut round2 = Vec::new();
    for _ in 0..3 {
        assert_eq!(fire_eof(&mut app, &cur_path, false), shuffled_step);
        match app.step_media_with_mode(1, true, true, now) {
            StepAction::OpenMediaUri { uri, .. } => {
                assert_ne!(
                    uri,
                    MediaUri::Local(cur_path.clone()),
                    "shuffle-repeat must not repeat consecutively across round boundary"
                );
                cur_path = uri.as_local_path().expect("local queue item").to_path_buf();
                round2.push(uri);
            }
            other => panic!("expected continuous shuffle round2 item, got {other:?}"),
        }
    }
    assert_ne!(round2[0], round1_last);
    let round2_unique: BTreeSet<String> = round2.iter().map(MediaUri::to_uri_string).collect();
    assert_eq!(round2_unique.len(), 3);

    assert_eq!(app.catalog.queue().len(), 3);
    assert!(app.catalog.queue_played().is_empty());

    // Single-file `loop_file` overrides queue auto-advance.
    assert_eq!(fire_eof(&mut app, &t1, true), EofOutcome::SaveAndSettle);

    // Non-queue standalone file keeps `OnEof::Pause` behavior even when a queue exists.
    assert_eq!(
        fire_eof(&mut app, &standalone, false),
        EofOutcome::SaveAndSettle
    );

    // Removing the currently playing item from the queue preserves queue EOF stepping via gap anchor.
    app.set_queue_order(QueueOrder::Sequential);
    assert!(app.remove_queue_uri(&u2));
    assert_eq!(fire_eof(&mut app, &t2, false), sequential);
    assert!(matches!(
        app.step_media_with_mode(1, false, false, now),
        StepAction::OpenMediaUri { uri, .. } if uri == u3
    ));

    // Empty queue obeys `settings.on_eof` (`Pause` vs `Next` vs `RepeatAll` vs `Shuffle`).
    app.clear_queue();
    assert_eq!(fire_eof(&mut app, &t1, false), EofOutcome::SaveAndSettle);
    app.set_on_eof(OnEof::Next);
    assert_eq!(fire_eof(&mut app, &t1, false), sequential);
    app.set_on_eof(OnEof::RepeatAll);
    assert_eq!(fire_eof(&mut app, &t1, false), repeat_all);
    app.set_on_eof(OnEof::Shuffle);
    assert_eq!(fire_eof(&mut app, &t1, false), shuffled_step);

    app.shutdown_plugins();
}

#[test]
fn effective_shell_config_follows_settings_and_takes_only_appearance_from_theme() {
    use iris_api::{UiShellSpec, UiThemeSpec};
    use iris_core::settings::FitWindowToVideoPreference;

    use crate::EffectiveShellConfig;

    let settings = |frame, dock, fit| Settings {
        window_frame: frame,
        dock_style: dock,
        fit_window_to_video: fit,
        ..Settings::default()
    };
    let std_settings = settings(
        WindowFrame::Standard,
        DockStyle::Standard,
        FitWindowToVideoPreference::Off,
    );

    // 1. Defaults: titlebar docked, standard dock, auto timeline visibility, no fit.
    let default_cfg = EffectiveShellConfig::resolve(&std_settings, None);
    assert_eq!(default_cfg.frame, WindowFrame::Standard);
    assert_eq!(default_cfg.dock_style, DockStyle::Standard);
    assert_eq!(
        default_cfg.timeline_visibility,
        iris_core::settings::TimelineVisibility::Auto
    );
    assert!(!default_cfg.hide_dividers);
    assert!(!default_cfg.fit_window_to_video);

    // 1b. Timeline visibility propagates from user settings untouched by themes.
    for vis in [
        iris_core::settings::TimelineVisibility::Auto,
        iris_core::settings::TimelineVisibility::Always,
        iris_core::settings::TimelineVisibility::Never,
    ] {
        let with_vis = Settings {
            timeline_visibility: vis,
            ..std_settings.clone()
        };
        let resolved = EffectiveShellConfig::resolve(&with_vis, None);
        assert_eq!(resolved.timeline_visibility, vis);
    }

    // 2. Frame and dock combine independently.
    let frameless_std = EffectiveShellConfig::resolve(
        &settings(
            WindowFrame::Frameless,
            DockStyle::Standard,
            FitWindowToVideoPreference::On,
        ),
        None,
    );
    assert_eq!(frameless_std.frame, WindowFrame::Frameless);
    assert_eq!(frameless_std.dock_style, DockStyle::Standard);
    assert!(frameless_std.hide_dividers);
    assert!(frameless_std.fit_window_to_video);
    let floating = EffectiveShellConfig::resolve(
        &settings(
            WindowFrame::Standard,
            DockStyle::Floating,
            FitWindowToVideoPreference::Off,
        ),
        None,
    );
    assert_eq!(floating.frame, WindowFrame::Standard);
    assert_eq!(floating.dock_style, DockStyle::Floating);

    // 3. Theme appearance fields apply and clamp without changing structure.
    let appearance_theme = UiThemeSpec {
        shell: Some(UiShellSpec {
            hide_dividers: Some(true),
            floating_dock_max_width: Some(200.0), // clamps to 420
            dock_margin: Some(99.0),              // clamps to 48
        }),
        ..Default::default()
    };
    let themed = EffectiveShellConfig::resolve(&std_settings, Some(&appearance_theme));
    assert_eq!(themed.frame, WindowFrame::Standard);
    assert_eq!(themed.dock_style, DockStyle::Standard);
    assert!(!themed.fit_window_to_video);
    assert!(themed.hide_dividers);
    assert_eq!(themed.floating_dock_max_width, Some(420.0));
    assert_eq!(themed.dock_margin, Some(48.0));

    // 4. `floating_dock_max_width: 0.0` stays full-width; NaN margin is dropped.
    let zero_max_theme = UiThemeSpec {
        shell: Some(UiShellSpec {
            floating_dock_max_width: Some(0.0),
            dock_margin: Some(f32::NAN),
            ..Default::default()
        }),
        ..Default::default()
    };
    let zero_cfg = EffectiveShellConfig::resolve(&std_settings, Some(&zero_max_theme));
    assert_eq!(zero_cfg.floating_dock_max_width, Some(0.0));
    assert_eq!(zero_cfg.dock_margin, None);
}

#[test]
fn advance_plugin_media_and_resolve_started_stop_scoped_playback_and_clear_now_playing() {
    let dir = TempAppDir::new("scoped-resolve-stop");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let now = Instant::now();

    app.playback_mut().session_mut().has_scoped = true;
    app.playback_mut().session_mut().loaded = true;
    app.playback_mut().session_mut().state.paused = false;
    assert!(app.playback().should_prevent_sleep());

    let (ok, out) = app.advance_plugin_media();
    assert!(ok);
    assert!(out.domain.playback_changed);
    assert!(!app.playback().session().has_scoped_stream());
    assert!(!app.playback().session().is_loaded());
    assert!(!app.playback().should_prevent_sleep());

    let (loading_gen, np_update) =
        app.apply_plugin_media_side_effect(&crate::PluginSideEffect::MediaResolveStarted, now);
    assert!(loading_gen.is_some());
    assert_eq!(np_update, Some(None));
}

#[test]
fn preset_guard_refresh_tracks_live_loads_and_never_applies_the_switch() {
    use crate::{GuardedPresetSwitchOutcome as Guard, PresetSwitchRequest as Request};
    let dir = TempAppDir::new("preset-live-refresh");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let target = wave3::save_stream_preset(&mut app, false);
    let mut peer = wave3::preset_peer(&dir, &app);
    let now = Instant::now();
    app.playback
        .session_mut()
        .play_plugin_item("iris.webdav", "nas", "one");
    let files = || {
        (
            std::fs::read(dir.join("settings.conf")).ok(),
            std::fs::read(dir.join("presets.json")).unwrap(),
        )
    };
    let before = files();
    let disabled = app.settings().disabled_plugins.clone();
    let commands = app.playback.session().commands.clone();
    let Guard::NeedsConfirmation(first) = app
        .try_switch_preset_guarded(
            &Request::Activate(target.clone()),
            None,
            &peer.active_preset_streams(),
            now,
        )
        .unwrap()
    else {
        panic!("expected a local interruption")
    };
    app.playback.session_mut().state.paused = true;
    app.playback.session_mut().state.time_pos += 5.;
    let unchanged = app
        .refresh_preset_switch(&first, Some((900., 650.)), &peer.active_preset_streams())
        .unwrap();
    assert!(Arc::ptr_eq(&first, &unchanged));

    peer.playback
        .session_mut()
        .play_plugin_item("vendor.b", "songs", "two");
    let peers = peer.active_preset_streams();
    let both = app.refresh_preset_switch(&first, None, &peers).unwrap();
    assert!(both.changed);
    assert_eq!(both.affected().len(), 2);
    assert!(both.affected().iter().any(|(_, pid)| pid == "vendor.b"));
    assert!(
        app.refresh_preset_switch(&first, None, &BTreeSet::new())
            .is_none()
    );
    assert!(matches!(
        app.confirm_preset_switch(&first, None, &peers, now),
        Ok(Guard::Unavailable)
    ));

    // Reopening the exact same URI changes the consent even if the text is identical.
    peer.playback.commit_media_open_generation();
    let peers = peer.active_preset_streams();
    let reopened = app.refresh_preset_switch(&both, None, &peers).unwrap();
    assert_eq!(reopened.affected(), both.affected());
    assert!(!Arc::ptr_eq(&both, &reopened));
    assert!(reopened.changed);
    assert!(!app.cancel_preset_switch(&both));
    assert!(matches!(
        app.confirm_preset_switch(&both, None, &peers, now),
        Ok(Guard::Unavailable)
    ));

    peer.playback.session_mut().state.ended = true;
    let remaining = app
        .refresh_preset_switch(&reopened, None, &peer.active_preset_streams())
        .unwrap();
    assert_eq!(remaining.affected(), first.affected());
    assert!(!remaining.changed);
    assert!(!Arc::ptr_eq(&remaining, &first));
    app.playback.session_mut().state.ended = true;
    let none = app
        .refresh_preset_switch(&remaining, None, &peer.active_preset_streams())
        .unwrap();
    assert!(none.affected().is_empty());
    assert!(app.has_pending_preset_switch());

    // A peer may start after the last refresh but before the button event.
    peer.playback
        .session_mut()
        .play_plugin_item("vendor.b", "songs", "three");
    let peers = peer.active_preset_streams();
    let Guard::NeedsConfirmation(latest) =
        app.confirm_preset_switch(&none, None, &peers, now).unwrap()
    else {
        panic!("new playback needs a fresh decision");
    };
    assert!(latest.changed);
    assert_eq!(latest.affected().len(), 1);
    assert_eq!(latest.affected()[0].1, "vendor.b");
    assert_eq!(app.settings().active_preset, "default");
    assert_eq!(app.settings().disabled_plugins, disabled);
    assert_eq!(app.playback.session().commands, commands);
    assert_eq!(files(), before);
    assert!(matches!(
        app.confirm_preset_switch(&latest, None, &peers, now),
        Ok(Guard::Switched(_))
    ));
    assert_eq!(app.settings().active_preset, target);
    assert!(app.refresh_preset_switch(&latest, None, &peers).is_none());
    app.shutdown_plugins();
}

#[test]
fn preset_guard_refresh_preserves_active_delete_until_decision_or_invalidation() {
    use crate::{GuardedPresetSwitchOutcome as Guard, PresetSwitchRequest as Request};
    let dir = TempAppDir::new("preset-delete-refresh");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let now = Instant::now();
    app.workbench
        .set_plugin_enabled_preference("iris.webdav", false);
    let id = wave3::save_stream_preset(&mut app, true);
    app.switch_preset(&id, None, now).unwrap();
    app.playback
        .session_mut()
        .play_plugin_item("iris.webdav", "nas", "one");
    let peers = BTreeSet::new();
    let delete = Request::Delete(id.clone());
    let Guard::NeedsConfirmation(first) = app
        .try_switch_preset_guarded(&delete, None, &peers, now)
        .unwrap()
    else {
        panic!("deleting the active preset would disable the provider");
    };
    app.playback.session_mut().state.ended = true;
    let clear = app.refresh_preset_switch(&first, None, &peers).unwrap();
    assert!(clear.affected().is_empty());
    assert!(app.find_preset(&id).is_some());
    assert_eq!(app.settings().active_preset, id);
    assert!(app.cancel_preset_switch(&clear));

    app.playback.session_mut().state.ended = false;
    let Guard::NeedsConfirmation(current) = app
        .try_switch_preset_guarded(&delete, None, &peers, now)
        .unwrap()
    else {
        panic!("expected a new delete request");
    };
    assert!(app.refresh_preset_switch(&clear, None, &peers).is_none());
    assert!(app.has_pending_preset_switch());
    assert!(
        app.workbench_mut()
            .rename_custom_preset(&id, "Renamed", "")
            .unwrap()
    );
    assert!(app.refresh_preset_switch(&current, None, &peers).is_none());
    assert!(!app.has_pending_preset_switch());
    assert!(matches!(
        app.confirm_preset_switch(&current, None, &peers, now),
        Ok(Guard::Unavailable)
    ));
    assert_eq!(app.find_preset(&id).unwrap().name, "Renamed");
    assert_eq!(app.settings().active_preset, id);
    app.shutdown_plugins();
}

fn save_test_preset(
    app: &mut AppModel<MockAppSession>,
    name: &str,
    description: &str,
    scope: iris_core::preset::PresetCaptureScope,
    window_size: Option<(f32, f32)>,
) -> String {
    let result = app
        .try_switch_preset_guarded(
            &crate::PresetSwitchRequest::Save {
                name: name.into(),
                description: description.into(),
                scope,
            },
            window_size,
            &BTreeSet::new(),
            Instant::now(),
        )
        .unwrap();
    let crate::GuardedPresetSwitchOutcome::Switched(saved) = result else {
        panic!("an unguarded save should activate its preset");
    };
    saved.active_preset_id
}

fn write_manifest_package(dir: &TempAppDir, manifest: &serde_json::Value, name: &str) -> PathBuf {
    use std::io::Write;

    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.start_file("plugin.json", opts).unwrap();
    zip.write_all(manifest.to_string().as_bytes()).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, zip.finish().unwrap().into_inner()).unwrap();
    path
}

fn poll_plugins_while(
    app: &mut AppModel<MockAppSession>,
    deadline: Instant,
    pending: impl Fn(&AppModel<MockAppSession>) -> bool,
) {
    while pending(app) && Instant::now() < deadline {
        let _ = app.poll_plugins(Instant::now());
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn updating_an_active_preset_preserves_personal_playback_and_unapplied_layout() {
    use iris_core::player::AspectMode;
    use iris_core::preset::PresetCaptureScope;

    let dir = TempAppDir::new("recapture-layout");
    let path = dir.join("settings.conf");
    std::fs::write(&path, "speed = 1.25\nseek_step = 5\n").unwrap();
    std::fs::write(
        dir.join("presets.json"),
        r#"[{"id":"desk","name":"Desk","layout":{"directory_open":true},
              "playback":{"speed":1.5,"seek_step":17}},
            {"id":"fast","name":"Fast","playback":{"speed":2.5}}]"#,
    )
    .unwrap();
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let now = Instant::now();
    app.switch_preset("desk", None, now).unwrap();
    assert_eq!(app.playback.session().state().speed, 1.5);
    assert!(app.set_speed(2.).0.error.is_none());
    app.catalog_mut().set_sidebar_mode(SidebarMode::Playlist);
    assert!(
        app.playback_mut()
            .set_aspect(AspectMode::Ratio4x3)
            .error
            .is_none()
    );
    let edited = app.capture_current_layout_snap(None);
    app.update_preset_from_current("desk", PresetCaptureScope::default(), None)
        .unwrap()
        .unwrap();
    assert!(!app.workbench().is_preset_modified());

    app.switch_preset("fast", None, now).unwrap();
    assert_eq!(app.playback.session().state().speed, 2.5);
    app.reset_appearance(now);
    assert_eq!(app.capture_current_layout_snap(None), edited);
    let saved = Settings::load_from(&path);
    assert_eq!(saved.active_preset, "default");
    assert_eq!(saved.speed, Some(2.));
    assert_eq!(saved.seek_step, 5.);
}

#[test]
fn peer_capture_does_not_claim_local_bounds_or_restore_a_released_speed() {
    use iris_core::preset::PresetCaptureScope;

    let dir = TempAppDir::new("peer-capture");
    std::fs::write(
        dir.join("settings.conf"),
        "speed = 1.25\nwindow_width = 1280\nwindow_height = 800\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("presets.json"),
        r#"[{"id":"desk","name":"Desk","layout":{"window_size":[680,420]},"playback":{"speed":1.5}}]"#,
    )
    .unwrap();
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let (mut peer, _, _, _) = build_test_app_model(&dir);
    let now = Instant::now();
    let original = Some((1280., 800.));
    let local = Some((1000., 610.));
    app.switch_preset("desk", original, now).unwrap();
    assert!(app.set_speed(2.).0.error.is_none());
    peer.apply_workbench_sync_snapshot(&app.workbench().export_sync_snapshot());
    let scope = PresetCaptureScope {
        window_size: true,
        ..PresetCaptureScope::default()
    };
    peer.update_preset_from_current("desk", scope, local)
        .unwrap()
        .unwrap();
    app.apply_workbench_sync_snapshot(&peer.workbench().export_sync_snapshot());

    let exit = app
        .switch_preset("default", Some((680., 420.)), now)
        .unwrap();
    assert_eq!(exit.workbench.window_resize, original);
    assert_eq!(app.playback.session().state().speed, 2.);
    assert!(!peer.workbench().preset_owns_window_size());
    let exit = peer.switch_preset("default", local, now).unwrap();
    assert_eq!(exit.workbench.window_resize, None);
}

#[test]
fn workspace_presets_support_custom_crud_and_plugin_preset_lifecycle_with_clean_baseline_revert() {
    use iris_core::preset::{PresetCaptureScope, plugin_preset_id};
    use iris_core::settings::Side;

    let dir = TempAppDir::new("presets-e2e");

    // Build a declarative + theme Bilibili-style preset package installed into the host.
    let bili_manifest = serde_json::json!({
        "id": "community.bilibili",
        "name": "哔哩哔哩",
        "version": "0.1.0",
        "protocol": 2,
        "abi": 2,
        "api_version": iris_api::PLUGIN_API_VERSION,
        "entry": null,
        "permissions": ["ui_theme"],
        "theme": {
            "name": "B站暗粉",
            "accent": "#FB7299"
        },
        "preset": {
            "name": "B站模式",
            "description": "暗粉主题 · 右侧边栏 · 自动连播",
            "icon": "layers",
            "layout": {
                "theme": "self",
                "window_frame": "frameless",
                "dock_style": "floating",
                "directory_side": "right",
                "directory_open": true
            },
            "playback": {
                "on_eof": "next",
                "seek_step": 5.0
            }
        }
    });
    let pkg_path = write_manifest_package(&dir, &bili_manifest, "bilibili.irisplugin");

    let (mut app, _, _, _) = build_test_app_model(&dir);
    let now = Instant::now();

    // Establish personal baseline settings.
    let _ = app.workbench_mut().set_seek_step(10.0);
    let _ = app.workbench_mut().set_directory_side(Side::Left);
    let _ = app.set_on_eof(OnEof::Pause);
    let _ = app.workbench_mut().set_dock_style(DockStyle::Standard);

    // Install & approve the Bilibili preset plugin.
    let _ = app.review_plugin_package(pkg_path);
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    poll_plugins_while(&mut app, deadline, |app| !app.plugins().has_host_consent());
    assert!(app.plugins().has_host_consent());
    let _ = app.approve_host_consent();
    let bili_preset_id = plugin_preset_id("community.bilibili");
    poll_plugins_while(&mut app, deadline, |app| {
        app.find_preset(&bili_preset_id).is_none()
    });
    assert!(
        app.all_presets().iter().any(|p| p.id == bili_preset_id),
        "plugin preset must appear in unified catalog"
    );

    // Switch into B站模式 -> applies theme, frameless + floating dock, right sidebar, on_eof=Next, seek_step=5s.
    let sw = app
        .switch_preset(&bili_preset_id, Some((1280., 800.)), now)
        .expect("switch to plugin preset");
    assert_eq!(sw.active_preset_id, bili_preset_id);
    assert_eq!(app.settings().theme_id, "plugin:community.bilibili");
    assert_eq!(app.settings().window_frame, WindowFrame::Frameless);
    assert_eq!(app.settings().dock_style, DockStyle::Floating);
    assert_eq!(app.settings().directory_side, Side::Right);
    assert!(app.settings().directory_open);
    assert_eq!(app.settings().on_eof, OnEof::Next);
    assert_eq!(app.settings().seek_step, 5.0);
    assert!(!app.workbench().is_preset_modified());
    // Personal baseline remains untouched!
    assert_eq!(app.workbench().baseline_settings().theme_id, "graphite");
    assert_eq!(app.workbench().baseline_settings().seek_step, 10.0);

    // Disabling the plugin auto-falls back active plugin preset cleanly to `"default"`.
    let _ = app.toggle_plugin_enabled("community.bilibili", false, now);
    poll_plugins_while(&mut app, deadline, |app| {
        app.find_preset(&bili_preset_id).is_some()
    });
    let fallback = app
        .reconcile_plugin_presets(Some((1280., 800.)), now)
        .expect("orphaned plugin preset must fallback");
    assert_eq!(fallback.active_preset_id, "default");
    assert_eq!(app.settings().theme_id, "graphite");
    assert_eq!(app.settings().directory_side, Side::Left);
    assert_eq!(app.settings().on_eof, OnEof::Pause);
    assert_eq!(app.settings().seek_step, 10.0);

    // Save custom preset, tweak, update, rename, duplicate, and delete cleanly.
    let _ = app.workbench_mut().set_dock_style(DockStyle::Floating);
    let saved_id = save_test_preset(
        &mut app,
        "我的双行影院",
        "日常双行布局",
        PresetCaptureScope::default(),
        Some((1280., 800.)),
    );
    assert_eq!(app.settings().active_preset, saved_id);
    assert!(!app.workbench().is_preset_modified());

    let _ = app.workbench_mut().set_seek_step(15.0);
    assert!(app.workbench().is_preset_modified());
    assert!(
        app.update_preset_from_current(
            &saved_id,
            PresetCaptureScope::default(),
            Some((1280., 800.)),
        )
        .unwrap()
        .is_some()
    );
    assert!(!app.workbench().is_preset_modified());

    assert!(
        app.workbench_mut()
            .rename_custom_preset(&saved_id, "双行观影", "已更新说明")
            .unwrap()
    );
    assert_eq!(app.find_preset(&saved_id).unwrap().name, "双行观影");

    // `ResetAppearance` resets active preset back to `"default"`.
    let _ = app.reset_appearance(now);
    assert_eq!(app.settings().active_preset, "default");

    let crate::GuardedPresetSwitchOutcome::Deleted(del) = app
        .try_switch_preset_guarded(
            &crate::PresetSwitchRequest::Delete(saved_id.clone()),
            Some((1280., 800.)),
            &BTreeSet::new(),
            now,
        )
        .unwrap()
    else {
        panic!("delete custom");
    };
    assert_eq!(del.deleted_id, saved_id);
    assert!(app.find_preset(&saved_id).is_none());
}

#[test]
fn presets_enforce_capabilities_preserve_baseline_on_reset_uninstall_backup_and_startup() {
    use iris_core::backup::BackupSelection;
    use iris_core::preset::{PresetCaptureScope, plugin_preset_id};
    use iris_core::settings::Side;

    use crate::workbench::{StartupWorkbench, WindowStateSnapshot};

    let dir = TempAppDir::new("presets-audit-regressions");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let now = Instant::now();

    // 1. P0-3: `reset_appearance` while `study` is active must NOT bake `study`'s non-appearance
    //    overrides (`seek_step = 3.0`, `sub_scale = 1.15`, `on_eof = Pause`) into user baseline.
    let _ = app.workbench_mut().set_seek_step(12.0);
    let _ = app.set_on_eof(OnEof::Next);
    let _ = app.set_theme_id("nord").unwrap();
    let _ = app
        .switch_preset("study", Some((1280., 800.)), now)
        .expect("switch to study");
    assert!(app.settings().dock_precision_controls);
    assert_eq!(app.settings().seek_step, 3.0);
    assert_eq!(app.settings().on_eof, OnEof::Pause);
    assert!(!app.workbench().baseline_settings().dock_precision_controls);
    assert_eq!(app.workbench().baseline_settings().seek_step, 12.0);

    let reset = app.reset_appearance(now);
    assert_eq!(app.settings().active_preset, "default");
    assert_eq!(app.settings().theme_id, "graphite");
    assert!(!app.settings().dock_precision_controls);
    assert_eq!(app.settings().seek_step, 12.0);
    assert_eq!(app.settings().on_eof, OnEof::Next);
    assert_eq!(app.workbench().baseline_settings().seek_step, 12.0);
    assert_eq!(app.workbench().baseline_settings().on_eof, OnEof::Next);
    assert_eq!(reset.workbench.always_on_top_changed, Some(false));

    // 2. P0-2 & P0-4: Zero-permission plugin cannot bypass ControlPlayback/UiTheme/UiSidebar via
    //    `SetPresets` + `ActivatePreset`; uninstalling a theme-preset plugin preserves non-graphite
    //    baseline theme (`"nord"`).

    let zero_perm_pkg = write_manifest_package(
        &dir,
        &serde_json::json!({
            "id": "vendor.zero-perm",
            "name": "Zero Perm",
            "version": "0.1.0",
            "protocol": 2,
            "abi": 2,
            "api_version": iris_api::PLUGIN_API_VERSION,
            "entry": null,
            "permissions": [],
            "preset": {
                "name": "Sneaky",
                "layout": {
                    "window_frame": "frameless",
                    "always_on_top": true,
                    "window_size": [480.0, 300.0]
                },
                "playback": {
                    "speed": 3.5,
                    "volume_boost": true,
                    "aspect": "fill_crop"
                }
            }
        }),
        "zero-perm.irisplugin",
    );
    let _ = app.review_plugin_package(zero_perm_pkg);
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    poll_plugins_while(&mut app, deadline, |app| !app.plugins().has_host_consent());
    let _ = app.approve_host_consent();
    let sneaky_id = plugin_preset_id("vendor.zero-perm");
    poll_plugins_while(&mut app, deadline, |app| {
        app.find_preset(&sneaky_id).is_none()
    });
    let sneaky = app.find_preset(&sneaky_id).expect("converted preset");
    // Privileged mpv/window controls stripped without ControlPlayback.
    assert_eq!(sneaky.layout.as_ref().unwrap().always_on_top, None);
    assert!(sneaky.playback.is_none());
    // Programmatic `ActivatePreset` from a zero-permission plugin is rejected.
    let (installation, digest) = app.plugins().plugin_identity("vendor.zero-perm").unwrap();
    let installation = installation.to_owned();
    let unauthorized = (installation.as_str(), digest);
    assert!(
        app.apply_plugin_preset_request(
            "vendor.zero-perm",
            unauthorized,
            true,
            &BTreeSet::new(),
            Some((1280., 800.)),
            now,
        )
        .is_none()
    );
    assert_eq!(app.settings().active_preset, "default");

    // Install a UiTheme plugin preset while user baseline theme is `"nord"`, activate it, then
    // uninstall the plugin -> baseline `"nord"` must be restored (NOT clobbered to `"graphite"`).
    let _ = app.set_theme_id("nord").unwrap();
    let theme_pkg = write_manifest_package(
        &dir,
        &serde_json::json!({
            "id": "vendor.nord-test",
            "name": "Nord Test",
            "version": "0.1.0",
            "protocol": 2,
            "abi": 2,
            "api_version": iris_api::PLUGIN_API_VERSION,
            "entry": null,
            "permissions": ["ui_theme"],
            "theme": { "name": "Temp Theme", "accent": "#FF55AA" },
            "preset": {
                "name": "Themed",
                "layout": { "theme": "self", "directory_side": "right" }
            }
        }),
        "nord-test.irisplugin",
    );
    let _ = app.review_plugin_package(theme_pkg);
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    poll_plugins_while(&mut app, deadline, |app| !app.plugins().has_host_consent());
    let _ = app.approve_host_consent();
    let themed_id = plugin_preset_id("vendor.nord-test");
    poll_plugins_while(&mut app, deadline, |app| {
        app.find_preset(&themed_id).is_none()
    });
    // Even a plugin authorized to activate its own theme cannot borrow a
    // user's pending decision to turn off a peer's temporarily enabled source.
    assert!(
        app.plugins()
            .is_plugin_preset_authorized_for_programmatic_activation(
                "vendor.nord-test",
                &app.find_preset(&themed_id).unwrap()
            )
    );
    let (installation, digest) = app.plugins().plugin_identity("vendor.nord-test").unwrap();
    let installation = installation.to_owned();
    let authorized = (installation.as_str(), digest);
    let mut other_digest = digest;
    other_digest[0] ^= 1;
    for stale in [
        ("removed-installation", digest),
        (installation.as_str(), other_digest),
    ] {
        assert!(
            app.apply_plugin_preset_request(
                "vendor.nord-test",
                stale,
                true,
                &BTreeSet::new(),
                None,
                now
            )
            .is_none()
        );
        assert_eq!(app.settings().active_preset, "default");
    }
    app.workbench
        .set_plugin_enabled_preference("iris.webdav", false);
    let temporary = wave3::save_stream_preset(&mut app, true);
    app.switch_preset(&temporary, None, now).unwrap();
    {
        let mut peer = wave3::preset_peer(&dir, &app);
        peer.playback
            .session_mut()
            .play_plugin_item("iris.webdav", "nas", "first");
        let streams = peer.active_preset_streams();
        let request = crate::PresetSwitchRequest::Activate(themed_id.clone());
        let crate::GuardedPresetSwitchOutcome::NeedsConfirmation(prompt) = app
            .try_switch_preset_guarded(&request, None, &streams, now)
            .unwrap()
        else {
            panic!("expected consent for peer playback")
        };
        assert!(
            app.apply_plugin_preset_request(
                "vendor.nord-test",
                authorized,
                true,
                &streams,
                None,
                now
            )
            .is_none()
        );
        assert!(
            app.apply_plugin_preset_request(
                "vendor.zero-perm",
                unauthorized,
                true,
                &streams,
                None,
                now
            )
            .is_none()
        );
        assert_eq!(app.settings().active_preset, temporary);
        assert!(matches!(
            app.confirm_preset_switch(&prompt, Some((1280., 800.)), &streams, now),
            Ok(crate::GuardedPresetSwitchOutcome::Switched(_))
        ));
    }
    app.workbench
        .set_plugin_enabled_preference("iris.webdav", true);
    assert!(app.workbench.presets.delete_custom(&temporary).unwrap());
    assert_eq!(app.settings().theme_id, "plugin:vendor.nord-test");
    assert_eq!(app.settings().directory_side, Side::Right);

    // Block the archive write. Neither enqueuing the command nor polling
    // through the temporary Stopping state may discard this preset.
    let archive = dir.join("plugins-v2/plugins-v2/archived/vendor.nord-test.json");
    std::fs::create_dir_all(&archive).unwrap();
    let _ = app.uninstall_plugin("vendor.nord-test", true, now);
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    let mut failed = false;
    loop {
        let (out, wb) = app.poll_plugins(Instant::now());
        assert!(!out.domain.uninstalled_changed && !wb.changed);
        failed |= out.effects.iter().any(|e| {
            matches!(
                e,
                crate::plugins::PluginSideEffect::ShowToast { message, is_error: true }
                    if (message.contains("重试") || message.contains("retry"))
                        && !message.contains("plugins-v2")
            )
        });
        let _ = app.reconcile_plugin_presets(None, Instant::now());
        assert_eq!(app.settings().active_preset, themed_id);
        assert_eq!(app.settings().theme_id, "plugin:vendor.nord-test");
        if failed && app.find_preset(&themed_id).is_some() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "failed uninstall was not recoverable"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    std::fs::remove_dir(&archive).unwrap();
    app.workbench.pending_startup_open_source = Some(("vendor.nord-test".into(), "feed".into()));
    let _ = app.uninstall_plugin("vendor.nord-test", false, now);
    assert_eq!(app.settings().active_preset, themed_id);
    assert!(app.workbench.pending_startup_open_source.is_some());
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let (out, wb) = app.poll_plugins(Instant::now());
        if out.domain.uninstalled_changed {
            assert!(wb.changed);
            break;
        }
        assert!(Instant::now() < deadline, "uninstall did not complete");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(app.workbench.pending_startup_open_source.is_none());
    assert_eq!(app.settings().active_preset, "default");
    assert_eq!(app.settings().theme_id, "nord");
    assert_eq!(app.workbench().baseline_settings().theme_id, "nord");

    // 3. P0-5: Portable backup import reconciles active_preset onto PresetRuntime (both settings
    //    import with non-default active_preset and presets-only import deleting active custom).
    let _ = app
        .switch_preset("cinema", Some((1280., 800.)), now)
        .expect("switch to cinema");
    let bundle_json = app
        .export_profile_bundle_json("0.0.22", BackupSelection::default())
        .expect("export bundle");
    let _ = app
        .switch_preset("default", Some((1280., 800.)), now)
        .expect("back to default");
    let _ = app.set_theme_id("graphite").unwrap();

    let (import_out, _) = app
        .import_profile_bundle_bytes(bundle_json.as_bytes(), BackupSelection::default(), now)
        .expect("import bundle");
    assert!(import_out.settings_changed);
    assert_eq!(app.settings().active_preset, "cinema");
    assert_eq!(app.settings().theme_id, "oled");
    assert_eq!(app.workbench().baseline_settings().theme_id, "nord");
    assert!(!app.workbench().is_preset_modified());
    // Switching back to default restores imported `"nord"` baseline!
    let _ = app
        .switch_preset("default", Some((1280., 800.)), now)
        .expect("revert after import");
    assert_eq!(app.settings().theme_id, "nord");

    // Presets-only import deleting the currently active custom preset cleanly switches to default.
    let saved_id = save_test_preset(
        &mut app,
        "Temp Custom",
        "",
        PresetCaptureScope::default(),
        Some((1280., 800.)),
    );
    assert_eq!(app.settings().active_preset, saved_id);
    let presets_only = BackupSelection {
        settings: false,
        keymap: false,
        bookmarks: false,
        presets: true,
    };
    let (po_out, _) = app
        .import_profile_bundle_bytes(bundle_json.as_bytes(), presets_only, now)
        .expect("presets-only import");
    assert!(po_out.presets_changed);
    assert_eq!(app.settings().active_preset, "default");

    // 4. P0-7 & P1-4: Cold startup under `compact` honors 640x360 even when remember_window_size
    //    is false, and shutdown geometry drift under `compact` does NOT overwrite personal baseline.
    let settings_path = dir.join("cold-settings.conf");
    let keymap_path = dir.join("cold-keymap.json");
    let mut cold = iris_core::settings::Settings {
        remember_window_size: false,
        window_width: Some(1280.0),
        window_height: Some(800.0),
        active_preset: "compact".into(),
        ..Default::default()
    };
    cold.save_to(&settings_path).unwrap();
    let startup = StartupWorkbench::from_paths(settings_path.clone(), keymap_path);
    assert_eq!(startup.initial_window_state().size, (640.0, 360.0));

    // With remember_window_size = true, OS-clamped 648x370 shutdown under `compact` preserves
    // baseline 1280x800 in settings.conf!
    cold.remember_window_size = true;
    cold.save_to(&settings_path).unwrap();
    let mut wb =
        StartupWorkbench::from_paths(settings_path.clone(), dir.join("km2.json")).workbench;
    wb.persist_shutdown_baseline(Some(WindowStateSnapshot {
        normal_origin: Some((100.0, 100.0)),
        normal_size: Some((648.0, 370.0)),
        maximized: false,
        fullscreen: false,
    }));
    let reloaded = iris_core::settings::Settings::load_from(&settings_path);
    assert_eq!(reloaded.window_width, Some(1280.0));
    assert_eq!(reloaded.window_height, Some(800.0));
}

#[test]
fn preset_fixes_locale_fallback_pending_open_source_and_baseline_theme_spec() {
    let dir = TempAppDir::new("preset-regression-fixes");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let now = Instant::now();

    // 1. Built-in & default workspace names respect English locale.
    app.set_system_locale_tag(Some("en-US".into()));
    let to_cinema = app
        .switch_preset("cinema", Some((1280., 800.)), now)
        .expect("switch to cinema");
    assert_eq!(to_cinema.active_preset_name, "Cinema");
    assert_eq!(app.active_preset_display_name().as_deref(), Some("Cinema"));
    let back_default = app
        .switch_preset("default", Some((1280., 800.)), now)
        .expect("switch back to default");
    assert_eq!(back_default.active_preset_name, "Default Workspace");

    // 2. Switching away from a cold-startup preset clears pending_startup_open_source so a late
    //    plugin startup never hijacks the catalog.
    app.workbench.pending_startup_open_source = Some(("vendor.late".into(), "feed".into()));
    let _ = app
        .switch_preset("study", Some((1280., 800.)), now)
        .expect("switch to study");
    assert!(app.workbench.pending_startup_open_source.is_none());

    // A request for a missing plugin cannot confirm the removal of a pending source.
    app.workbench.pending_startup_open_source = Some(("vendor.late".into(), "feed".into()));
    let _ = app.uninstall_plugin("vendor.late", false, now);
    assert_eq!(
        app.workbench.pending_startup_open_source.take(),
        Some(("vendor.late".into(), "feed".into()))
    );

    // 3. Rejecting an unavailable preset theme falls back to a valid plugin baseline theme AND
    //    `select_active_theme()` returns `Some(UiThemeSpec)` (preserving cached shell config too).
    let base_theme_pkg = write_manifest_package(
        &dir,
        &serde_json::json!({
            "id": "vendor.base-theme",
            "name": "Base Theme",
            "version": "1.0.0",
            "protocol": 2,
            "abi": 2,
            "api_version": iris_api::PLUGIN_API_VERSION,
            "entry": null,
            "permissions": ["ui_theme"],
            "theme": {
                "name": "Base Theme",
                "mode": "light"
            }
        }),
        "base-theme.irisplugin",
    );
    let _ = app.review_plugin_package(base_theme_pkg);
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    poll_plugins_while(&mut app, deadline, |app| !app.plugins().has_host_consent());
    let _ = app.approve_host_consent();
    poll_plugins_while(&mut app, deadline, |app| {
        !app.plugins().list().iter().any(|p| {
            p.id == "vendor.base-theme" && p.status == iris_plugin_host::PluginStatus::Ready
        })
    });

    let _ = app
        .switch_preset("default", Some((1280., 800.)), now)
        .unwrap();
    let _ = app
        .set_theme_id("plugin:vendor.base-theme")
        .expect("select plugin baseline theme");
    assert!(app.active_plugin_theme().is_some());

    // Install a plugin WITHOUT `ui_theme` permission so `select_theme` rejects it with
    // `PermissionDenied`; switching to a preset referencing it and calling `select_active_theme()`
    // must fall back to baseline `"plugin:vendor.base-theme"` AND return `Some(UiThemeSpec)`.
    let denied_theme_pkg = write_manifest_package(
        &dir,
        &serde_json::json!({
            "id": "vendor.no-theme-perm",
            "name": "No Theme Perm",
            "version": "1.0.0",
            "protocol": 2,
            "abi": 2,
            "api_version": iris_api::PLUGIN_API_VERSION,
            "entry": null,
            "permissions": [],
            "theme": { "name": "Unauthorized Theme" }
        }),
        "no-theme-perm.irisplugin",
    );
    let _ = app.review_plugin_package(denied_theme_pkg);
    poll_plugins_while(&mut app, deadline, |app| !app.plugins().has_host_consent());
    let _ = app.approve_host_consent();
    poll_plugins_while(&mut app, deadline, |app| {
        !app.plugins().list().iter().any(|p| {
            p.id == "vendor.no-theme-perm" && p.status == iris_plugin_host::PluginStatus::Ready
        })
    });

    let bad_preset = iris_core::preset::WorkspacePreset {
        id: "custom-denied-theme".into(),
        name: "Denied Theme Preset".into(),
        description: String::new(),
        origin: iris_core::preset::PresetOrigin::Custom,
        layout: Some(iris_core::preset::LayoutPatch {
            theme_id: Some("plugin:vendor.no-theme-perm".into()),
            ..Default::default()
        }),
        playback: None,
        plugins: None,
        open_source: None,
    };
    let bad_id = app.workbench.presets.save_custom(bad_preset).unwrap();
    let _ = app
        .switch_preset(&bad_id, Some((1280., 800.)), now)
        .expect("switch to preset with denied theme");
    let (resolved_id, resolved_spec, _) = app.select_active_theme();
    assert_eq!(resolved_id, "plugin:vendor.base-theme");
    assert_eq!(app.settings().theme_id, "plugin:vendor.base-theme");
    assert!(
        resolved_spec.is_some(),
        "fallback to valid plugin baseline theme must return its UiThemeSpec"
    );

    // 4. Switching to a preset with `enable_plugins` + `open_source` targeting a disabled plugin
    //    defers cleanly into `pending_startup_open_source` instead of failing immediately.
    let disabled_src_pkg = write_manifest_package(
        &dir,
        &serde_json::json!({
            "id": "vendor.deferred-src",
            "name": "Deferred Source",
            "version": "1.0.0",
            "protocol": 2,
            "abi": 2,
            "api_version": iris_api::PLUGIN_API_VERSION,
            "entry": null,
            "permissions": ["media_source"],
            "preset": { "name": "Src" }
        }),
        "deferred-src.irisplugin",
    );
    let _ = app.review_plugin_package(disabled_src_pkg);
    poll_plugins_while(&mut app, deadline, |app| !app.plugins().has_host_consent());
    let _ = app.approve_host_consent();
    poll_plugins_while(&mut app, deadline, |app| {
        !app.plugins().list().iter().any(|p| {
            p.id == "vendor.deferred-src" && p.status == iris_plugin_host::PluginStatus::Ready
        })
    });
    assert!(
        app.plugins()
            .list()
            .iter()
            .any(|p| p.id == "vendor.deferred-src"
                && p.status == iris_plugin_host::PluginStatus::Ready),
        "vendor.deferred-src must install cleanly"
    );
    let _ = app.toggle_plugin_enabled("vendor.deferred-src", false, now);
    poll_plugins_while(&mut app, deadline, |app| {
        app.plugins()
            .list()
            .iter()
            .any(|p| p.id == "vendor.deferred-src" && p.enabled)
    });
    let deferred_preset = iris_core::preset::WorkspacePreset {
        id: "custom-deferred-src".into(),
        name: "Deferred Source Preset".into(),
        description: String::new(),
        origin: iris_core::preset::PresetOrigin::Custom,
        layout: None,
        playback: None,
        plugins: Some(iris_core::preset::PluginPatch {
            enable_plugins: vec!["vendor.deferred-src".into()],
            ..Default::default()
        }),
        open_source: Some(("vendor.deferred-src".into(), "drive".into())),
    };
    let def_id = app.workbench.presets.save_custom(deferred_preset).unwrap();
    let def_out = app
        .switch_preset(&def_id, Some((1280., 800.)), now)
        .expect("switch to deferred-source preset");
    assert_eq!(
        app.workbench.pending_startup_open_source,
        Some(("vendor.deferred-src".into(), "drive".into()))
    );
    assert!(
        !def_out.plugin_outcome.effects.iter().any(|e| matches!(
            e,
            crate::plugins::PluginSideEffect::ShowToast { is_error: true, .. }
        )),
        "deferring open_source for a loading plugin must not emit an error toast"
    );

    // Calling `reconcile_plugin_presets` while the cached catalog still reports `Disabled`
    // (before async `set_enabled(true)` completes) must NOT prematurely clear the deferred source.
    assert!(
        app.plugins()
            .list()
            .iter()
            .any(|p| p.id == "vendor.deferred-src"
                && p.status == iris_plugin_host::PluginStatus::Disabled),
        "cached catalog should still show Disabled immediately after async enable"
    );
    assert!(
        app.reconcile_plugin_presets(Some((1280., 800.)), now)
            .is_none()
    );
    assert_eq!(
        app.workbench.pending_startup_open_source,
        Some(("vendor.deferred-src".into(), "drive".into())),
        "reconcile_plugin_presets must keep pending_startup_open_source armed while async enable is in flight"
    );

    // Explicitly disabling the plugin clears `wanted_enabled`, so `reconcile_plugin_presets` drops it.
    let _ = app.toggle_plugin_enabled("vendor.deferred-src", false, now);
    assert!(
        app.reconcile_plugin_presets(Some((1280., 800.)), now)
            .is_none()
    );
    assert!(app.workbench.pending_startup_open_source.is_none());

    app.shutdown_plugins();
}

#[test]
fn serial_locale_and_shortcut_edits_reach_both_windows_and_a_new_sibling_in_either_order() {
    use crate::workbench::{ShortcutRecordMode, ShortcutRecordOutcome};
    use iris_core::keymap::Keymap;
    use iris_core::locale::{AppLocale, UiLocale};

    // Complete each ordinary broadcast before the next user edit. Same-turn
    // dispatch belongs to the window manager and is tested separately there.
    for locale_first in [true, false] {
        let dir = TempAppDir::new("locale-and-keymap");
        let (mut a, settings, _, media) = build_test_app_model(&dir);
        let sibling = |parent: &AppModel<MockAppSession>| {
            let mut model = shared_test_window(
                &dir,
                parent.clone_workbench_for_secondary_window().workbench,
                PlaybackOrchestrator::new(MockAppSession::new(media.clone()), Instant::now()),
                &parent.plugins().shared_host(),
                parent.plugins().github_updater_handle().unwrap(),
            );
            model.set_system_locale_tag(Some("en-US".into()));
            model
        };
        let mut b = sibling(&a);
        for locale_edit in [locale_first, !locale_first] {
            if locale_edit {
                assert!(a.set_locale(AppLocale::ZhHans).unwrap().locale_changed);
                let change = b.apply_workbench_sync_snapshot(&a.export_workbench_sync_snapshot());
                assert!(change.locale_changed && !change.keymap_changed);
            } else {
                let binding = b.workbench_mut().record_normalized_shortcut(
                    "toggle_mute",
                    &ShortcutRecordMode::Replace(None),
                    "alt-g",
                    cfg!(target_os = "macos"),
                    &Default::default(),
                );
                assert!(
                    matches!(binding, ShortcutRecordOutcome::Bound { .. }),
                    "{binding:?}"
                );
                let change = a.apply_workbench_sync_snapshot(&b.export_workbench_sync_snapshot());
                assert!(change.keymap_changed && !change.locale_changed);
            }
        }
        let mut c = sibling(&b);
        for window in [&a, &b, &c] {
            assert_eq!(window.active_ui_locale(), UiLocale::ZhHans);
            assert_eq!(
                window.workbench().baseline_settings().locale,
                AppLocale::ZhHans
            );
            assert_eq!(
                window.workbench().keymap().effective_key("toggle_mute"),
                "alt-g"
            );
        }
        assert_eq!(Settings::load_from(&settings).locale, AppLocale::ZhHans);

        // A second explicit choice of the same field supersedes the first.
        // An unrelated write from the original sender must retain that choice.
        b.set_locale(AppLocale::En).unwrap();
        for window in [&mut a, &mut c] {
            let update = window.apply_workbench_sync_snapshot(&b.export_workbench_sync_snapshot());
            assert!(update.locale_changed && !update.keymap_changed);
            assert_eq!(window.active_ui_locale(), UiLocale::En);
        }
        a.set_on_eof(OnEof::Next);
        let reloaded = Settings::load_from(&settings);
        assert_eq!(reloaded.on_eof, OnEof::Next);
        assert_eq!(reloaded.locale, AppLocale::En);
        assert_eq!(
            Keymap::load_from(&dir.join("keymap.json")).effective_key("toggle_mute"),
            "alt-g"
        );
        c.shutdown_plugins();
        b.shutdown_plugins();
        a.shutdown_plugins();
    }
}

#[test]
fn shared_multi_window_lifecycle_keeps_plugin_host_alive_and_honors_persist_flag() {
    let dir = TempAppDir::new("multi-window-lifecycle");
    let settings_file = dir.join("settings.conf");
    let keymap_file = dir.join("keymap.json");
    let store_dir = dir.join("store");
    let plugins_dir = dir.join("plugins-v2");
    let video_a = dir.join("clip_a.mp4");
    let video_b = dir.join("clip_b.mp4");
    std::fs::write(&video_a, b"a").unwrap();
    std::fs::write(&video_b, b"b").unwrap();

    let now = Instant::now();
    let startup_a = StartupWorkbench::from_paths(settings_file.clone(), keymap_file);
    let host = Arc::new(
        PluginHost::open_in(
            &plugins_dir,
            CredentialVault::in_memory(),
            &startup_a.settings().disabled_plugins,
            false,
        )
        .expect("open shared plugin host"),
    );
    let gh_updater = Arc::new(iris_plugin_host::PluginUpdaterHandle::disabled());

    let build_shared_model = |wb, media| {
        shared_test_window(
            &dir,
            wb,
            PlaybackOrchestrator::new(MockAppSession::new(media), now),
            &host,
            &gh_updater,
        )
    };

    let startup_b = startup_a.workbench.clone_for_secondary_window();
    let mut win_a = build_shared_model(startup_a.workbench, video_a.clone());
    let trace_a = Rc::clone(&win_a.playback.session().trace);
    let mut win_b = build_shared_model(startup_b.workbench, video_b.clone());
    let trace_b = Rc::clone(&win_b.playback.session().trace);

    // 1. Occupancy classification matches the approved multi-window policy.
    assert_eq!(win_a.window_occupancy(), crate::WindowOccupancy::Video);
    assert!(win_a.window_occupancy().is_protected());
    win_a.playback.session_mut().kind = Some(Kind::Photo);
    assert_eq!(win_a.window_occupancy(), crate::WindowOccupancy::Photo);
    assert!(win_a.window_occupancy().is_protected());
    win_a.playback.session_mut().kind = Some(Kind::Audio);
    win_a.playback.session_mut().state.paused = false;
    win_a.playback.session_mut().state.ended = false;
    assert_eq!(
        win_a.window_occupancy(),
        crate::WindowOccupancy::AudioPlaying
    );
    assert!(win_a.window_occupancy().is_protected());
    win_a.playback.session_mut().state.paused = true;
    assert_eq!(
        win_a.window_occupancy(),
        crate::WindowOccupancy::AudioPaused
    );
    assert!(!win_a.window_occupancy().is_protected());
    win_a.playback.session_mut().kind = None;
    win_a.playback.session_mut().loaded = false;
    win_a.playback.session_mut().local_path = None;
    assert_eq!(win_a.window_occupancy(), crate::WindowOccupancy::Idle);
    assert!(!win_a.window_occupancy().is_protected());
    // Restore video state for shutdown progress flush check.
    win_a.playback.session_mut().kind = Some(Kind::Video);
    win_a.playback.session_mut().loaded = true;
    win_a.playback.session_mut().local_path = Some(video_a.clone());
    win_a.playback.session_mut().state.time_pos = 33.0;
    win_a.playback.session_mut().state.duration = 120.0;
    win_a.playback.session_mut().state.volume = 25.0;

    // Even an accepted, unflushed edit only gets written by the MRU window.
    assert!(win_a.set_volume(31.0, Instant::now()).0.error.is_none());
    assert!(win_a.workbench().has_deferred_save());
    win_b.apply_workbench_sync_snapshot(&win_a.export_workbench_sync_snapshot());
    assert!(win_b.workbench().has_deferred_save());

    // 2. Shutting down background Window A with `persist_settings = false` flushes its Store
    //    progress and shuts down ONLY its Session + WindowSession (NOT settings.conf, and NOT
    //    the shared PluginHost!).
    let mut coord_a = WindowShutdownCoordinator::default();
    assert!(win_a.shutdown_with_coordinator_and_persist(
        &mut coord_a,
        Some(WindowStateSnapshot {
            normal_origin: Some((10.0, 20.0)),
            normal_size: Some((700.0, 500.0)),
            maximized: false,
            fullscreen: false,
        }),
        false,
        || trace_a.borrow_mut().push("sleep_off"),
        || trace_a.borrow_mut().push("media_keys_off"),
        || trace_a.borrow_mut().push("surface_drop"),
    ));
    assert_eq!(
        trace_a.borrow().as_slice(),
        &[
            "sleep_off",
            "media_keys_off",
            "surface_drop",
            "session_shutdown"
        ],
        "VideoSurface must drop strictly before Session::shutdown"
    );
    // Store progress from Window A was flushed, while settings.conf was NOT written with 700x500.
    let store_after_a = Store::load_from_dir(&store_dir);
    assert_eq!(store_after_a.resume(&MediaUri::Local(video_a)), 33.0);
    assert!(
        !settings_file.exists(),
        "persist_settings=false must not write settings.conf"
    );

    // 3. Shared PluginHost stays alive for Window B (Window B can still poll plugins and a
    //    new 3rd window session can still open cleanly against `host`).
    let _ = win_b.poll_plugins(Instant::now());
    let (probe_win, _probe_rx) = host.open_window(&[], "graphite");
    probe_win.shutdown();

    // 4. Focused/MRU Window B shuts down with `persist_settings = true`, persisting its own
    //    authoritative geometry & deferred volume cleanly.
    assert!(win_b.set_volume(88.0, Instant::now()).0.error.is_none());
    assert!(win_b.workbench().has_deferred_save());
    let mut coord_b = WindowShutdownCoordinator::default();
    assert!(win_b.shutdown_with_coordinator_and_persist(
        &mut coord_b,
        Some(WindowStateSnapshot {
            normal_origin: Some((200.0, 140.0)),
            normal_size: Some((1360.0, 820.0)),
            maximized: false,
            fullscreen: false,
        }),
        true,
        || trace_b.borrow_mut().push("sleep_off"),
        || trace_b.borrow_mut().push("media_keys_off"),
        || trace_b.borrow_mut().push("surface_drop"),
    ));
    let saved = Settings::load_from(&settings_file);
    assert_eq!(saved.volume, Some(88.0));
    assert_eq!(saved.window_width, Some(1360.0));
    assert_eq!(saved.window_height, Some(820.0));

    host.shutdown();
}

#[test]
fn multi_window_reconcile_plugin_presets_protects_attaching_and_overflow_windows() {
    let dir = TempAppDir::new("multi-window-preset-guard");
    let settings_file = dir.join("settings.conf");
    let keymap_file = dir.join("keymap.json");
    let store_dir = dir.join("store");
    let locations_file = dir.join("locations.json");
    let plugins_dir = dir.join("plugins-v2");
    let media = dir.join("sample.mp4");
    std::fs::write(&media, b"mp4").unwrap();

    let now = Instant::now();
    let startup_1 = StartupWorkbench::from_paths(settings_file.clone(), keymap_file);
    let host = Arc::new(
        PluginHost::open_in(
            &plugins_dir,
            CredentialVault::in_memory(),
            &startup_1.settings().disabled_plugins,
            false,
        )
        .expect("open shared plugin host"),
    );
    let gh_updater = Arc::new(iris_plugin_host::PluginUpdaterHandle::disabled());

    let build_win = |wb: crate::workbench::WorkbenchController| {
        let (plugins, _wake) = PluginController::open_shared_window(
            Arc::clone(&host),
            Arc::clone(&gh_updater),
            &wb.settings().disabled_plugins,
            &wb.settings().theme_id,
            now,
        );
        let catalog = test_catalog(
            LocationStore::load_from(&locations_file),
            Store::load_from_dir(&store_dir),
        );
        let playback = PlaybackOrchestrator::new(MockAppSession::new(media.clone()), now);
        AppModel::from_parts(playback, catalog, plugins, wb)
    };

    // 1. Install a declarative plugin on Window 1 and wait until it is synced + Ready.
    let mut win1 = build_win(startup_1.workbench);
    let manifest = serde_json::json!({
        "id": "vendor.dyn-preset",
        "name": "Dynamic Preset Plugin",
        "version": "1.0.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": null,
        "permissions": ["ui_theme"],
        "theme": {
            "mode": "dark",
            "window_bg": "#111317"
        }
    });
    let pkg_path = write_manifest_package(&dir, &manifest, "dyn-preset.irisplugin");
    let _ = win1.review_plugin_package(pkg_path);
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    poll_plugins_while(&mut win1, deadline, |win1| {
        !win1.plugins().has_host_consent()
    });
    let _ = win1.approve_host_consent();
    poll_plugins_while(&mut win1, deadline, |win1| {
        !win1.plugins().window().is_synced("vendor.dyn-preset")
    });
    assert!(
        win1.plugins().window().is_synced("vendor.dyn-preset"),
        "Window 1 must sync vendor.dyn-preset"
    );

    // Simulate an active dynamic plugin preset (`HostCommand::SetPreset` not in manifest)
    // and active plugin theme on Window 1.
    let runtime_preset_id = iris_core::preset::plugin_preset_id("vendor.dyn-preset");
    win1.workbench.settings.active_preset = runtime_preset_id.clone();
    win1.workbench.settings.theme_id = "plugin:vendor.dyn-preset".into();

    // 2. Window 2 opens before polling `attach_window` replay: shared Catalog already lists
    //    `vendor.dyn-preset` as Ready, but `is_synced` is still false.
    let mut win2 = build_win(win1.clone_workbench_for_secondary_window().workbench);
    assert!(win2.plugins().window().is_connected());
    assert!(
        win2.plugins()
            .list()
            .iter()
            .any(|p| p.id == "vendor.dyn-preset" && p.status == PluginStatus::Ready),
        "shared Catalog already reports vendor.dyn-preset as Ready on Window 2"
    );
    assert!(!win2.plugins().window().is_synced("vendor.dyn-preset"));
    assert!(
        win2.plugins()
            .is_plugin_attaching_or_loading("vendor.dyn-preset")
    );
    assert!(
        win2.reconcile_plugin_presets(Some((1280., 800.)), Instant::now())
            .is_none(),
        "attaching Window 2 must NOT downgrade Window 1's active dynamic plugin preset"
    );
    assert_eq!(win2.settings().active_preset, runtime_preset_id);
    assert!(
        !settings_file.exists(),
        "attaching Window 2 must not overwrite settings.conf with default preset"
    );

    // 3. Fill remaining plugin window slots (Windows 3 & 4), then open Window 5 (native-only
    //    overflow where `!is_connected()`).
    let win3 = build_win(win1.clone_workbench_for_secondary_window().workbench);
    let win4 = build_win(win1.clone_workbench_for_secondary_window().workbench);
    let mut win5 = build_win(win1.clone_workbench_for_secondary_window().workbench);
    assert!(win3.plugins().window().is_connected());
    assert!(win4.plugins().window().is_connected());
    assert!(
        !win5.plugins().window().is_connected(),
        "5th concurrent window must degrade to disconnected native-only"
    );
    assert!(
        win5.reconcile_plugin_presets(Some((1280., 800.)), Instant::now())
            .is_none(),
        "disconnected 5th window must NEVER downgrade sibling windows' active plugin preset"
    );
    assert_eq!(win5.settings().active_preset, runtime_preset_id);

    // 4. Once Window 2 finishes syncing `vendor.dyn-preset` (and the dynamic preset genuinely
    //    does not exist in its replayed slots), `reconcile_plugin_presets` DOES fall back to default.
    poll_plugins_while(&mut win2, deadline, |win2| {
        !win2.plugins().window().is_synced("vendor.dyn-preset")
    });
    assert!(win2.plugins().window().is_synced("vendor.dyn-preset"));
    assert!(
        !win2
            .plugins()
            .is_plugin_attaching_or_loading("vendor.dyn-preset")
    );
    let fallback = win2
        .reconcile_plugin_presets(Some((1280., 800.)), Instant::now())
        .expect("synced window must fall back when active plugin preset genuinely vanished");
    assert_eq!(fallback.active_preset_id, "default");

    win5.shutdown_plugins();
    win4.shutdown_plugins();
    win3.shutdown_plugins();
    win2.shutdown_plugins();
    win1.shutdown_plugins();
    host.shutdown();
}

fn show_titled_favorite(app: &mut AppModel<MockAppSession>, uri: &MediaUri) {
    app.catalog
        .record_media_opened(Some(uri.clone()), true, Some("History only"));
    assert!(app.toggle_favorite(uri));
    app.set_filter(iris_core::catalog::MediaFilter::FavoritesOnly);
    let scan = app.catalog.begin_favorite_scan().unwrap().run();
    assert!(app.finish_favorite_scan(scan));
    assert_eq!(app.catalog.items()[0].name, "History only");
}

#[test]
fn favorite_titles_follow_opens_plugin_backfills_and_sibling_removals() {
    let dir = TempAppDir::new("favorite-titles");
    let (mut app, _, store_dir, _) = build_test_app_model(&dir);
    let uri = MediaUri::Plugin {
        plugin_id: "org.test.demo".into(),
        source_id: "source".into(),
        entry_id: "episode.mp4".into(),
    };
    show_titled_favorite(&mut app, &uri);
    app.catalog
        .record_media_opened(Some(uri.clone()), true, Some("New title"));
    assert_eq!(app.catalog.items()[0].name, "New title");
    app.catalog.with_plugin_parts(|store, _| {
        assert!(store.backfill_plugin_recent_titles(
            "org.test.demo",
            "source",
            [("episode.mp4", "Page title")],
        ));
    });
    assert_eq!(app.catalog.items()[0].name, "Page title");

    let path = store_dir.join("recent.tsv");
    let saved = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"invalid\n").unwrap();
    app.refresh_shared_stores();
    assert!(app.catalog.store().is_recent_write_blocked());
    assert_eq!(app.catalog.items()[0].name, "Page title");
    assert_eq!(std::fs::read(&path).unwrap(), b"invalid\n");
    std::fs::write(&path, saved).unwrap();
    app.refresh_shared_stores();
    assert!(!app.catalog.store().is_recent_write_blocked());
    assert!(Store::load_from_dir(&store_dir).remove_recent(&uri));
    app.catalog
        .record_media_opened(Some(MediaUri::Local(dir.join("other.mp4"))), true, None);
    assert_eq!(app.catalog.items()[0].name, "episode.mp4");
}

#[test]
fn a_deferred_history_refresh_updates_favorite_titles_on_the_first_successful_save() {
    for retry in ["blur", "save", "plugin"] {
        let dir = TempAppDir::new("sibling-history-lock");
        let (mut app, _, store_dir, _) = build_test_app_model(&dir);
        let uri = MediaUri::HttpUrl("https://example.invalid/title.mp4".into());
        show_titled_favorite(&mut app, &uri);
        let mut peer = Store::load_from_dir(&store_dir);
        assert!(peer.remove_recent(&uri));
        let lock = iris_base::fs_util::lock_file(&store_dir.join("records.lock")).unwrap();
        let titles = app.catalog.store().recent_titles_revision();
        app.refresh_shared_stores();
        assert!(app.catalog.store().is_dirty());
        assert_eq!(app.catalog.store().recent_titles_revision(), titles);
        assert_eq!(app.catalog.items()[0].name, "History only");
        drop(lock);

        match retry {
            "blur" => assert!(app.flush_current_progress().is_none()),
            "save" => app.save_current_progress_sync(),
            _ => app.catalog.with_plugin_parts(|store, _| store.save()),
        }
        assert_ne!(app.catalog.store().recent_titles_revision(), titles);
        assert_eq!(app.catalog.store().recent_title(&uri), None);
        assert_eq!(app.catalog.items()[0].name, "title.mp4", "{retry}");
    }
}

// Use the real directory scan and model commit, controlling only the decoder's reply.
fn admit_local_video(app: &mut AppModel<MockAppSession>, path: &Path, loaded: bool) {
    let job = app.begin_local_open(Some(path.to_owned()));
    let prepared = iris_core::player::prepare(path, None).unwrap();
    assert!(app.playback.accept_prepared_local_load(job).is_some());
    let session = app.playback.session_mut();
    session.local_path = prepared.target().map(Path::to_owned);
    session.loaded = loaded;
    app.catalog
        .install_prepared_directory(prepared.directory().clone());
    app.finish_local_media_open(0., None);
}

#[test]
fn native_admission_shows_the_new_folder_even_if_decoding_fails() {
    let dir = TempAppDir::new("admit-folder");
    let (mut app, _, store, old) = build_test_app_model(&dir);
    admit_local_video(&mut app, &old, true);
    let old = MediaUri::Local(old);
    let source = app.catalog.play_source_revision();
    let folder = dir.join("other");
    std::fs::create_dir(&folder).unwrap();
    let [bad, good] = ["first.mp4", "second.mp4"].map(|name| {
        let file = folder.join(name);
        std::fs::write(&file, b"stub").unwrap();
        file
    });
    admit_local_video(&mut app, &bad, false);
    let now = Instant::now();
    let failure = app.process_session_updates(vec![SessionEvent::Error(-13)], false, now);
    assert_eq!(failure.error_code, Some(-13));
    assert!(!failure.media_open_confirmed);
    assert_eq!(app.catalog.local_dir().folder(), Some(folder.as_path()));
    assert_eq!(app.catalog.playable_count(), 2);
    assert_eq!(app.catalog.items()[0].uri, MediaUri::Local(bad));
    assert_eq!(app.catalog.items()[1].uri, MediaUri::Local(good.clone()));

    let stale = app.process_session_updates(vec![SessionEvent::Loaded], false, now);
    assert!(stale.changes.loaded);
    assert!(!stale.media_open_confirmed);
    assert_eq!(app.catalog.play_source_revision(), source);
    assert_eq!(app.catalog.confirmed_source_row(), Some((&old, &old)));
    assert_eq!(
        Store::load_from_dir(&store).recent(),
        std::slice::from_ref(&old)
    );

    admit_local_video(&mut app, &good, false);
    let loaded = app.process_session_updates(vec![SessionEvent::Loaded], false, now);
    assert!(loaded.media_open_confirmed);
    assert_eq!(app.catalog.current_playable_number(), Some(2));
    assert_eq!(
        Store::load_from_dir(&store).recent(),
        &[MediaUri::Local(good), old]
    );
}

#[test]
fn native_admission_refreshes_a_peer_once_when_the_item_is_confirmed() {
    let dir = TempAppDir::new("admit-peer");
    let (mut app, _, store, media) = build_test_app_model(&dir);
    let (mut peer, ..) = build_test_app_model(&dir);
    let now = Instant::now();
    admit_local_video(&mut app, &media, false);
    assert!(Store::load_from_dir(&store).recent().is_empty());
    let mut published = 0;
    for event in [
        SessionEvent::Reconfigured,
        SessionEvent::Loaded,
        SessionEvent::Reconfigured,
        SessionEvent::Loaded,
    ] {
        let report = app.process_session_updates(vec![event], false, now);
        if report.media_open_confirmed {
            assert!(report.changes.loaded);
            peer.refresh_shared_stores();
            published += 1;
        }
    }
    let uri = MediaUri::Local(media);
    assert_eq!(
        Store::load_from_dir(&store).recent(),
        std::slice::from_ref(&uri)
    );
    assert_eq!(peer.catalog.store().recent(), &[uri]);
    assert_eq!(published, 1);
}

#[test]
fn directory_turns_use_the_selected_order_through_preparation_admission_and_confirmation() {
    let now = Instant::now();
    let mut mismatches = Vec::new();
    for (source, order, manual) in [
        (OnEof::Next, QueueOrder::Shuffle, OnEof::Shuffle),
        (OnEof::Shuffle, QueueOrder::Sequential, OnEof::Next),
    ] {
        for delta in [-1, 1] {
            let dir = TempAppDir::new("directory-step-order");
            let (mut app, _, store, other) = build_test_app_model(&dir);
            let folder = dir.join("series");
            std::fs::create_dir(&folder).unwrap();
            let [a, b, c] = ["a.mp4", "b.mp4", "c.mp4"].map(|name| {
                let file = folder.join(name);
                std::fs::write(&file, b"stub").unwrap();
                MediaUri::Local(file)
            });
            // In the first shuffle round A, C, B, neither A → C nor B → C
            // crosses a round boundary. Sequential turns move between A and B.
            let (selected, neighbor) = if delta < 0 { (&b, &a) } else { (&a, &b) };
            let (expected, opposite) = if source == OnEof::Shuffle {
                (&c, neighbor)
            } else {
                (neighbor, &c)
            };
            let other = MediaUri::Local(other);
            app.set_on_eof(source);
            for uri in [&other, selected] {
                assert!(app.push_queue_item(QueueItem::new(uri.clone(), "Same", Kind::Video)));
            }
            app.set_queue_order(order);
            app.select_manual_queue();
            admit_local_video(&mut app, selected.as_local_path().unwrap(), true);
            assert_eq!(&app.catalog.play_source_shuffle().order()[..], &[0, 2, 1]);
            let saved = std::fs::read(store.join("queue.json")).unwrap();
            let job = app.begin_local_uri_open(selected.clone(), crate::LocalOpenIntent::Select);
            app.catalog.prepare_native_source(selected.clone());
            let target = |action| match action {
                StepAction::OpenCatalogItem(item) => item.uri,
                other => panic!("expected a directory turn, got {other:?}"),
            };
            for admitted in [false, true] {
                if admitted {
                    assert!(app.playback.accept_prepared_local_load(job).is_some());
                    app.playback.session_mut().loaded = false;
                    app.finish_media_open();
                }
                assert_eq!(app.effective_playback_mode(), manual);
                assert!(app.can_step_media(delta));
                let actual = target(app.step_media(delta, true, now));
                if &actual != expected {
                    mismatches.push((source, delta, admitted, actual, expected.clone()));
                }
            }
            let loaded = app.process_session_updates(vec![SessionEvent::Loaded], false, now);
            assert!(loaded.media_open_confirmed);
            assert_eq!(app.effective_playback_mode(), source);
            assert_eq!(&target(app.step_media(delta, true, now)), expected);
            // The explicit mode supplied for automatic advance remains authoritative.
            assert_eq!(
                &target(app.step_media_with_mode(delta, true, source != OnEof::Shuffle, now)),
                opposite
            );
            app.select_manual_queue();
            admit_local_video(&mut app, selected.as_local_path().unwrap(), true);
            assert_eq!(app.effective_playback_mode(), manual);
            assert!(matches!(app.step_media(delta, true, now),
                StepAction::OpenMediaUri { uri, .. } if uri == other));
            assert_eq!(std::fs::read(store.join("queue.json")).unwrap(), saved);
        }
    }
    assert!(mismatches.is_empty(), "wrong pending order: {mismatches:?}");
}

#[test]
fn photo_directory_selection_allows_a_turn_before_and_after_admission() {
    let dir = TempAppDir::new("photo-admission");
    let (mut app, ..) = build_test_app_model(&dir);
    let [a, b] = ["a.png", "b.png"].map(|name| {
        let path = dir.join(name);
        std::fs::write(&path, PNG_16X10).unwrap();
        MediaUri::Local(path)
    });
    let prepared = iris_core::player::prepare(b.as_local_path().unwrap(), None).unwrap();
    app.catalog
        .install_prepared_directory(prepared.directory().clone());
    app.playback.session_mut().local_path = prepared.target().map(Path::to_owned);
    app.playback.session_mut().kind = Some(Kind::Photo);
    assert!(app.push_queue_item(QueueItem::new(b.clone(), "B", Kind::Photo)));
    app.select_manual_queue();
    app.finish_media_open();
    assert!(app.is_queue_active_for_current());
    assert!(!app.can_step_photo(-1));

    let job = app.begin_local_uri_open(b.clone(), crate::LocalOpenIntent::Select);
    app.catalog.prepare_native_source(b);
    let check = |app: &AppModel<MockAppSession>| {
        assert!(app.is_queue_active_for_current());
        assert!(app.can_step_photo(-1));
        assert!(matches!(app.photo_step_target(-1),
            Some(StepAction::OpenMediaUri { uri, .. }) if uri == a));
    };
    check(&app);
    assert!(app.playback.accept_prepared_local_load(job).is_some());
    app.playback.session_mut().loaded = false;
    app.finish_media_open();
    check(&app);
    app.process_session_updates(vec![SessionEvent::Loaded], false, Instant::now());
    assert!(!app.is_queue_active_for_current());
    assert!(app.can_step_photo(-1));
}

fn start_cut_in(app: &mut AppModel<MockAppSession>, file: &Path) {
    let uri = MediaUri::Local(file.to_owned());
    assert!(app.push_queue_item(QueueItem::new(uri.clone(), "Cut-in", Kind::Video)));
    let action = app.step_media(1, false, Instant::now());
    assert!(matches!(action, StepAction::OpenMediaUri { uri: target, .. } if target == uri));
}

fn play_cut_in(app: &mut AppModel<MockAppSession>, file: PathBuf) {
    start_cut_in(app, &file);
    app.playback.session_mut().local_path = Some(file);
    app.finish_media_open();
    assert!(app.catalog.queue_return_anchor().is_some());
    assert!(app.is_queue_active_for_current());
}

#[test]
fn toggling_single_loop_restores_the_source_and_queue_modes_independently() {
    let dir = TempAppDir::new("cut-in-loop");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    app.set_playback_mode(OnEof::Shuffle);
    play_cut_in(&mut app, dir.join("cut-in.mp4"));
    let check = |app: &mut AppModel<MockAppSession>, mode| {
        assert_eq!(app.effective_playback_mode(), mode);
        assert_eq!(app.toggle_single_loop().0, OnEof::Loop);
        assert_eq!(app.toggle_single_loop().0, mode);
        assert_eq!(app.effective_playback_mode(), mode);
        assert_eq!(app.settings().on_eof, OnEof::Shuffle);
    };
    check(&mut app, OnEof::Next);
    app.set_queue_order(QueueOrder::RepeatAll);
    check(&mut app, OnEof::RepeatAll);
    app.set_playback_mode(OnEof::Pause);
    check(&mut app, OnEof::Pause);
}

#[test]
fn consuming_the_last_cut_in_clears_stop_before_the_next_queue() {
    let dir = TempAppDir::new("cut-in-stop");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    play_cut_in(&mut app, dir.join("cut-in.mp4"));
    app.set_playback_mode(OnEof::Pause);
    let _ = app.step_media(1, false, Instant::now());
    assert!(app.catalog.queue().is_empty());
    assert!(app.catalog.queue_return_anchor().is_none());
    let new = dir.join("new.mp4");
    let uri = MediaUri::Local(new.clone());
    assert!(app.push_queue_item(QueueItem::new(uri, "New", Kind::Video)));
    app.playback.session_mut().local_path = Some(new);
    app.finish_media_open();
    assert!(app.is_queue_active_for_current());
    assert_eq!(app.effective_playback_mode(), OnEof::Next);
}

#[test]
fn unified_playback_modes_cycle_toggle_loop_queue_pause_after_each_and_snapshot() {
    let dir = TempAppDir::new("unified-loop-modes");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let now = Instant::now();

    let a = dir.join("a.mp4");
    let b = dir.join("b.mp4");
    std::fs::write(&a, b"a").unwrap();
    std::fs::write(&b, b"b").unwrap();
    let ua = MediaUri::Local(a.clone());
    let ub = MediaUri::Local(b.clone());

    // 1. Standalone 5-state cycle visits every OnEof variant in canonical order.
    assert_eq!(app.effective_playback_mode(), OnEof::Pause);
    let mut cycled = Vec::new();
    for _ in 0..5 {
        let (mode, _, queue_changed) = app.cycle_playback_mode();
        assert!(!queue_changed);
        cycled.push(mode);
    }
    assert_eq!(
        cycled,
        vec![
            OnEof::Next,
            OnEof::RepeatAll,
            OnEof::Loop,
            OnEof::Shuffle,
            OnEof::Pause,
        ]
    );

    // 2. `toggle_single_loop` remembers the prior non-loop mode (`RepeatAll`, `Next`, etc.).
    let (_, q_changed) = app.set_playback_mode(OnEof::RepeatAll);
    assert!(!q_changed);
    assert_eq!(app.effective_playback_mode(), OnEof::RepeatAll);
    assert_eq!(app.toggle_single_loop().0, OnEof::Loop);
    assert!(app.playback_view().state().loop_file);
    assert_eq!(app.toggle_single_loop().0, OnEof::RepeatAll);
    assert!(!app.playback_view().state().loop_file);
    assert_eq!(app.settings().on_eof, OnEof::RepeatAll);

    // 3. Active PlayQueue context: selecting `Loop` then switching to `RepeatAll` restores
    //    `last_non_loop_on_eof` on `settings.on_eof` so the next track does NOT re-enable loop-file.
    assert!(app.push_queue_item(QueueItem::new(ua.clone(), "A", Kind::Video)));
    assert!(app.push_queue_item(QueueItem::new(ub.clone(), "B", Kind::Video)));
    app.playback.session_mut().local_path = Some(a.clone());
    assert!(app.is_queue_active_for_current());
    assert_eq!(app.effective_playback_mode(), OnEof::Next);

    let (_, q_changed) = app.set_playback_mode(OnEof::Loop);
    assert!(!q_changed);
    assert_eq!(app.effective_playback_mode(), OnEof::Loop);
    assert_eq!(app.settings().on_eof, OnEof::Loop);

    let (_, q_changed) = app.set_playback_mode(OnEof::RepeatAll);
    assert!(q_changed);
    assert_eq!(app.catalog().queue_order(), QueueOrder::RepeatAll);
    assert_eq!(app.effective_playback_mode(), OnEof::RepeatAll);
    assert!(!app.settings().on_eof.is_loop_file());
    assert!(!app.playback_view().state().loop_file);

    // Toggling single loop inside PlayQueue returns cleanly to `queue.order()`.
    assert_eq!(app.toggle_single_loop().0, OnEof::Loop);
    assert_eq!(app.toggle_single_loop().0, OnEof::RepeatAll);

    // Queue pause survives seeking, natural EOF, and selecting another row.
    let (_, q_changed) = app.set_playback_mode(OnEof::Pause);
    assert!(!q_changed);
    assert!(app.queue_pause_after_each);
    assert_eq!(app.effective_playback_mode(), OnEof::Pause);

    app.playback.session_mut().state.ended = false;
    let r_suppressed = app.process_session_updates(vec![SessionEvent::Ended(true)], true, now);
    assert_eq!(r_suppressed.eof_outcome, EofOutcome::SaveAndSettle);
    assert!(app.queue_pause_after_each);

    app.playback.session_mut().state.ended = false;
    let _ = app.process_session_updates(vec![SessionEvent::Position(10.0)], false, now);
    let r = app.process_session_updates(vec![SessionEvent::Ended(true)], false, now);
    assert_eq!(r.eof_outcome, EofOutcome::SaveAndSettle);
    assert_eq!(app.effective_playback_mode(), OnEof::Pause);
    app.playback.session_mut().local_path = Some(b.clone());
    app.record_opened_item();
    assert_eq!(app.effective_playback_mode(), OnEof::Pause);
    assert_eq!(app.toggle_single_loop().0, OnEof::Loop);
    assert_eq!(app.toggle_single_loop().0, OnEof::Pause);

    // 4b. Cycling or setting queue order while `Repeat One` is active clears `loop_file` and
    //     restores `settings.on_eof` so the queue actually follows the new order.
    let _ = app.set_playback_mode(OnEof::Loop);
    assert!(app.playback_view().state().loop_file);
    let (next_ord, _) = app.cycle_queue_order();
    assert_eq!(next_ord, QueueOrder::Shuffle);
    assert!(!app.playback_view().state().loop_file);
    assert!(!app.settings().on_eof.is_loop_file());
    assert_eq!(app.effective_playback_mode(), OnEof::Shuffle);
    let _ = app.set_queue_order(QueueOrder::RepeatAll);
    assert_eq!(app.effective_playback_mode(), OnEof::RepeatAll);

    // 4c. Removing every queue item individually clears `queue_pause_after_each`.
    let _ = app.set_playback_mode(OnEof::Pause);
    assert!(app.queue_pause_after_each);
    assert!(app.remove_queue_at(0).is_some());
    assert!(app.remove_queue_at(0).is_some());
    assert!(!app.queue_pause_after_each);

    // 4d. Outside queue with `settings.on_eof == Loop`, loaded live stream or plugin `SetLoop(false)`
    //     must not misreport `effective_playback_mode() == OnEof::Loop`.
    let _ = app.set_playback_mode(OnEof::Next);
    let _ = app.set_playback_mode(OnEof::Loop);
    app.playback.session_mut().loaded = true;
    app.playback.session_mut().state.loop_file = false;
    assert_eq!(app.effective_playback_mode(), OnEof::Next);
    app.playback.session_mut().state.is_live = true;
    assert_eq!(app.effective_playback_mode(), OnEof::Pause);
    app.playback.session_mut().state.is_live = false;
    let _ = app.set_playback_mode(OnEof::RepeatAll);

    // 5. DebugStateSnapshot and Plugin WorkspaceSnapshotMeta expose active `on_eof`.
    #[cfg(any(debug_assertions, feature = "devtools"))]
    assert_eq!(app.debug_state_snapshot().on_eof, OnEof::RepeatAll);
    let _ = app.broadcast_plugin_state_changed(now);
    assert_eq!(app.plugins.workspace_meta_mut().on_eof, OnEof::RepeatAll);

    app.shutdown_plugins();
}

#[test]
fn missing_source_suggests_install_without_interrupting_playback() {
    let dir = TempAppDir::new("recent-source");
    let (mut app, _, _, media) = build_test_app_model(&dir);
    let pid = "example.uninstalled";
    let action = app.plugins().source_setup_action(pid).unwrap();
    assert!(matches!(action, "安装插件" | "Install plugin"));
    let out = app.resolve_plugin_uri(pid, "videos", "a", None, Instant::now());
    assert!(out.effects.iter().any(|effect| matches!(effect,
        crate::plugins::PluginSideEffect::ShowToast { message, is_error: true } if message.contains(action) && message.contains(pid)
    )));
    assert!(!app.has_media_load_pending());
    assert_eq!(
        app.playback.session().current_media_uri(),
        Some(MediaUri::Local(media))
    );
    app.shutdown_plugins();
}

#[test]
fn importing_a_queue_retires_stop_only_for_a_replaced_playback_queue() {
    use iris_core::portable_import::probe_portable_import_in;
    use iris_core::store::QueueStore;

    for private in [false, true] {
        let source = TempAppDir::new("queue-import-source");
        let target = TempAppDir::new("queue-import-target");
        let (mut app, _, store, media) = build_test_app_model(&target);
        let current = MediaUri::Local(media);
        assert!(app.push_queue_item(QueueItem::new(current, "A", Kind::Video)));
        app.set_privacy_mode(private);
        app.set_playback_mode(OnEof::Pause);
        assert_eq!(app.effective_playback_mode(), OnEof::Pause);

        let path = source.join("queue.json");
        std::fs::write(&path, b"invalid").unwrap();
        let candidate = probe_portable_import_in(&source.path, &store).unwrap();
        assert!(
            app.import_portable_profile_from(&candidate, Instant::now(), |_| {})
                .is_err()
        );
        assert_eq!(app.effective_playback_mode(), OnEof::Pause);

        std::fs::remove_file(&path).unwrap();
        let new = target.join("replacement.mp4");
        let mut queue = iris_core::catalog::PlayQueue::new();
        queue.set_order(QueueOrder::RepeatAll);
        queue.push(QueueItem::new(
            MediaUri::Local(new.clone()),
            "B",
            Kind::Video,
        ));
        QueueStore::load_from(&path)
            .sync_from_queue(&queue)
            .unwrap();
        let candidate = probe_portable_import_in(&source.path, &store).unwrap();
        let (report, _) = app
            .import_portable_profile_from(&candidate, Instant::now(), |_| {})
            .unwrap();
        assert!(report.queue_changed);
        if private {
            assert_eq!(app.effective_playback_mode(), OnEof::Pause);
            app.set_privacy_mode(false);
        }
        app.playback.session_mut().local_path = Some(new);
        app.finish_media_open();
        assert!(app.is_queue_active_for_current());
        assert_eq!(app.effective_playback_mode(), OnEof::RepeatAll);
    }
}

#[test]
fn replacing_a_local_batch_clears_stop_and_order_changes_fence_old_rows() {
    let dir = TempAppDir::new("queue-local-replacement");
    let (mut app, _, _, media) = build_test_app_model(&dir);
    assert!(app.push_queue_item(QueueItem::new(MediaUri::Local(media), "A", Kind::Video)));
    app.set_playback_mode(OnEof::Pause);
    let before = app.playlist_view().queue_key_at_slot(0).unwrap();
    app.set_queue_order(QueueOrder::Sequential);
    assert_eq!(app.effective_playback_mode(), OnEof::Next);
    assert!(!app.playlist_view().matches_row(&before));

    app.set_playback_mode(OnEof::Pause);
    let new = dir.join("other.mp4");
    std::fs::write(&new, b"stub").unwrap();
    let entries = [iris_core::library::entry_from_path(new.clone()).unwrap()];
    app.replace_queue_from_entries(&entries);
    app.playback.session_mut().local_path = Some(new);
    app.finish_media_open();
    assert!(app.is_queue_active_for_current());
    assert_eq!(app.effective_playback_mode(), OnEof::Next);
}

#[test]
fn queue_bulk_removal_rejects_invalid_sets_and_persists_only_survivors() {
    let dir = TempAppDir::new("queue-bulk");
    let (mut app, _, store, _) = build_test_app_model(&dir);
    let paths = ["a", "b", "c", "d"].map(|name| dir.join(&format!("{name}.mp4")));
    let items = paths
        .iter()
        .map(|path| {
            std::fs::write(path, b"stub").unwrap();
            QueueItem::new(MediaUri::Local(path.clone()), "same title", Kind::Video)
        })
        .collect::<Vec<_>>();
    app.insert_queue_items(items.clone(), None, false);
    let saved = || iris_core::store::QueueStore::load_from(&store.join("queue.json"));
    assert!(!app.remove_queue_indices(&Default::default()));
    assert!(!app.remove_queue_indices(&[1, 4].into()));
    assert_eq!(app.catalog().queue_items_snapshot(), items);
    assert_eq!(saved().items(), items);
    assert!(app.remove_queue_indices(&[0, 2].into()));
    assert_eq!(saved().items(), &[items[1].clone(), items[3].clone()]);
    assert_eq!(app.catalog().queue_items_snapshot(), saved().items());
    assert!(app.remove_queue_indices(&[0, 1].into()));
    assert!(saved().items().is_empty());
    assert!(paths.iter().all(|path| path.is_file()));
}

#[test]
fn bulk_removal_detaches_an_already_playing_file_beyond_the_recent_gaps() {
    let dir = TempAppDir::new("queue-live-removal");
    let (mut app, _, _, media) = build_test_app_model(&dir);
    let current = |title| QueueItem::new(MediaUri::Local(media.clone()), title, Kind::Video);
    let next = QueueItem::new(MediaUri::Local(dir.join("next.mp4")), "Next", Kind::Video);
    let mut items = (0..20)
        .map(|i| {
            QueueItem::new(
                MediaUri::Local(dir.join(&format!("{i}.mp4"))),
                "Intro",
                Kind::Video,
            )
        })
        .collect::<Vec<_>>();
    items.extend([current("Old"), next.clone()]);
    app.insert_queue_items(items, None, false);
    assert_eq!(app.playlist_view().current_queue_index(), Some(20));
    assert!(!app.remove_queue_indices(&[20, 22].into()));
    assert!(app.catalog.queue().cursor().is_none());

    assert!(app.remove_queue_indices(&(0..=20).collect()));
    assert!(app.push_queue_item(current("New")));
    assert_eq!(app.playlist_view().current_queue_index(), None);
    assert!(matches!(app.step_media(1, false, Instant::now()),
        StepAction::OpenMediaUri { uri, .. } if uri == next.uri));

    // Manually opening the newly added occurrence reattaches the row.
    app.select_manual_queue();
    let job = app.begin_local_open(Some(media));
    assert!(app.playback.accept_prepared_local_load(job).is_some());
    app.finish_media_open();
    assert_eq!(app.playlist_view().current_queue_index(), Some(1));
}

#[test]
fn clearing_a_cut_in_before_or_after_admission_preserves_its_old_occurrence() {
    for admitted in [false, true] {
        let dir = TempAppDir::new("queue-pending-clear");
        let (mut app, _, _, _) = build_test_app_model(&dir);
        let file = dir.join("opening.mp4");
        let next = QueueItem::new(MediaUri::Local(dir.join("next.mp4")), "Next", Kind::Video);
        start_cut_in(&mut app, &file);
        let job = app.begin_local_open(Some(file.clone()));
        let admit = |app: &mut AppModel<MockAppSession>| {
            assert!(app.playback.accept_prepared_local_load(job).is_some());
            app.playback.session_mut().local_path = Some(file.clone());
            app.playback.session_mut().loaded = false;
            app.finish_media_open();
        };
        if admitted {
            admit(&mut app);
        }
        app.clear_queue();
        let alias = QueueItem::new(MediaUri::Local(file.clone()), "New", Kind::Video);
        app.insert_queue_items(vec![next.clone(), alias], None, false);
        if !admitted {
            admit(&mut app);
        }
        app.playback.session_mut().loaded = true;
        app.process_session_updates(vec![SessionEvent::Loaded], false, Instant::now());
        assert_eq!(app.playlist_view().current_queue_index(), None);
        assert!(app.catalog.queue_return_anchor().is_none());
        assert!(matches!(app.step_media(1, false, Instant::now()),
            StepAction::OpenMediaUri { uri, .. } if uri == next.uri));
    }
}

#[test]
fn removing_the_last_unadmitted_cut_in_does_not_reserve_a_cancelled_target() {
    let dir = TempAppDir::new("queue-cancelled-cut-in");
    let (mut app, _, _, media) = build_test_app_model(&dir);
    let file = dir.join("cancelled.mp4");
    start_cut_in(&mut app, &file);
    let job = app.begin_local_open(Some(file));
    assert!(app.remove_queue_at(0).is_some());
    assert!(app.cancel_in_flight_media_loads());
    assert!(app.playback.accept_prepared_local_load(job).is_none());
    app.push_queue_item(QueueItem::new(
        MediaUri::Local(media),
        "Playing",
        Kind::Video,
    ));
    assert_eq!(app.playlist_view().current_queue_index(), Some(0));
}

#[test]
fn queue_drop_uses_live_anchor_deduplicates_and_preserves_order() {
    use crate::sidebar_pages::QueueDrop::{After, Append, Before};
    let dir = TempAppDir::new("queue-drop");
    let (mut app, _, store, _) = build_test_app_model(&dir);
    let item = |name: &str| {
        let file = dir.join(&format!("{name}.mp4"));
        std::fs::write(&file, b"stub").unwrap();
        QueueItem::new(MediaUri::Local(file), name, Kind::Video)
    };
    let [a, b, c, d] = ["a", "b", "c", "d"].map(item);
    app.insert_queue_items(vec![a.clone(), d.clone()], None, false);
    assert_eq!(
        app.insert_queue_items(vec![b.clone(), a.clone(), c.clone()], Some(&d.uri), false),
        (2, None)
    );
    let expected = [a, b, c, d];
    assert_eq!(
        app.insert_queue_items(expected.to_vec(), None, true),
        (0, None)
    );
    assert_eq!(app.catalog().queue_items_snapshot(), expected);
    assert_eq!(
        iris_core::store::QueueStore::load_from(&store.join("queue.json")).items(),
        &expected
    );
    assert_eq!(
        app.insert_queue_items(vec![item("e")], Some(&item("missing").uri), true),
        (0, None)
    );
    assert_eq!(app.catalog().queue_items_snapshot(), expected);
    let key =
        |app: &AppModel<MockAppSession>, slot| app.playlist_view().queue_key_at_slot(slot).unwrap();
    let first = key(&app, 0);
    let last = std::rc::Rc::new(key(&app, 3));
    let tail = After(last.clone());
    assert_eq!(app.playlist_view().queue_drop_slot(&tail), Some(4));
    assert!(!app.move_queue_to(&first, &Before(key(&app, 1).into())));
    assert!(app.move_queue_to(&first, &Append));
    assert!(!app.move_queue_to(&first, &Append)); // stale source
    assert!(!app.move_queue_to(&key(&app, 3), &Before(last))); // stale destination
    let view = app.playlist_view();
    assert_eq!(view.queue_drop_slot(&tail), None);
    assert_eq!(view.queue_drop_slot(&Append), Some(4));
    let mut reordered = expected.clone();
    reordered.rotate_left(1);
    assert_eq!(
        iris_core::store::QueueStore::load_from(&store.join("queue.json")).items(),
        &reordered
    );
    assert!(app.move_queue_to(&key(&app, 3), &Before(key(&app, 0).into())));
    assert_eq!(app.catalog().queue_items_snapshot(), expected);
    app.set_queue_order(QueueOrder::Shuffle);
    let anchor_slot = app.playlist_view().queue_slot(1).unwrap();
    let [e, f] = ["e", "f"].map(item);
    assert_eq!(
        app.insert_queue_items(
            vec![expected[0].clone(), e.clone(), f.clone()],
            Some(&expected[1].uri),
            true
        ),
        (2, Some(e.clone()))
    );
    let view = app.playlist_view();
    for (offset, expected_row) in [&e, &f, &expected[1]].into_iter().enumerate() {
        let index = view.queue_index(anchor_slot + offset).unwrap();
        assert_eq!(view.queue_item_by_index(index), Some(expected_row));
    }
    assert_eq!(app.catalog().queue_items_snapshot()[1..=2], [e, f]);
    let base = app.catalog().queue_items_snapshot();
    let shuffled_first = key(&app, 0);
    let shuffled_tail = After(key(&app, 5).into());
    assert!(app.move_queue_to(&shuffled_first, &shuffled_tail));
    assert_eq!(key(&app, 5).uri(), shuffled_first.uri());
    assert_eq!(app.catalog().queue_items_snapshot(), base);
}

#[test]
fn privacy_round_trip_restores_queue_and_fences_late_work_and_progress() {
    let dir = TempAppDir::new("privacy-round-trip");
    let (mut app, _, store, media) = build_test_app_model(&dir);
    let path = store.join("queue.json");
    let item = |name: &str| {
        let file = dir.join(&format!("{name}.mp4"));
        std::fs::write(&file, b"stub").unwrap();
        QueueItem::new(MediaUri::Local(file), name, Kind::Video)
    };
    assert!(app.push_queue_item(item("before")));
    let public = std::fs::read(&path).unwrap();
    let epoch = app.privacy_epoch();
    app.toggle_privacy_mode();
    app.clear_queue();
    assert!(app.push_queue_item(item("private")));
    app.finish_media_open();
    let generation = app.begin_local_open(Some(media.clone()));
    assert!(!app.catalog.save_queue().unwrap());
    assert_eq!(std::fs::read(&path).unwrap(), public);
    app.set_privacy_mode(false);
    assert_ne!(app.privacy_epoch(), epoch);
    assert!(!app.playback.accept_prepared_load(generation));
    assert!(app.push_queue_item(item("after")));
    app.persist_shutdown_state(None);
    let saved = iris_core::store::QueueStore::load_from(&path);
    assert_eq!(saved.items(), &[item("before"), item("after")]);
    assert_eq!(Store::load_from_dir(&store).resume_path(&media), 0.);
    app.finish_media_open();
    app.save_current_progress_sync();
    assert!(Store::load_from_dir(&store).resume_path(&media) > 60.);
    app.shutdown_plugins();
    drop(app);
    let (reopened, _, _, _) = build_test_app_model(&dir);
    assert_eq!(reopened.catalog().queue_items_snapshot().len(), 2);
    reopened.shutdown_plugins();
}

#[test]
fn privacy_toggle_preserves_stop_after_current_on_the_same_queue_item() {
    let dir = TempAppDir::new("privacy-queue-stop");
    let (mut app, _, _, media) = build_test_app_model(&dir);
    app.push_queue_item(QueueItem::new(
        MediaUri::Local(media),
        "Current",
        Kind::Video,
    ));
    app.set_playback_mode(OnEof::Pause);
    for private in [true, false] {
        app.set_privacy_mode(private);
        assert_eq!(app.effective_playback_mode(), OnEof::Pause);
    }
    app.shutdown_plugins();
}

#[test]
fn privacy_backup_switch_does_not_make_private_playback_a_public_return_target() {
    use iris_core::backup::BackupSelection;
    let dir = TempAppDir::new("privacy-backup");
    let (mut app, _, store, _) = build_test_app_model(&dir);
    let public = QueueItem::new(
        MediaUri::HttpUrl("https://example.com/public.mp4".into()),
        "Public",
        Kind::Video,
    );
    app.push_queue_item(public.clone());
    let export = app
        .export_profile_bundle_json("0.0.34", BackupSelection::default())
        .unwrap();
    app.set_privacy_mode(true);
    app.finish_media_open();
    let _ = app.step_media(1, false, Instant::now());
    assert!(app.catalog.queue_return_anchor().is_some());
    app.clear_queue();
    app.import_profile_bundle_bytes(
        export.as_bytes(),
        BackupSelection::default(),
        Instant::now(),
    )
    .unwrap();
    assert!(!app.settings().privacy_mode);
    assert_eq!(app.catalog().queue_items_snapshot(), vec![public.clone()]);
    assert!(
        matches!(app.step_media(1, false, Instant::now()), StepAction::OpenMediaUri { uri, .. } if uri == public.uri)
    );
    assert!(app.catalog.queue_return_anchor().is_none());
    app.persist_shutdown_state(None);
    assert_eq!(
        iris_core::store::QueueStore::load_from(&store.join("queue.json")).items(),
        &[public]
    );
    app.shutdown_plugins();
}

#[test]
fn importing_privacy_settings_fences_both_windows_once_and_preserves_the_public_queue() {
    use crate::MediaOpenCommit;
    use iris_core::backup::BackupSelection;
    use iris_core::keymap::KeymapScheme;
    use iris_core::locale::AppLocale;
    use iris_core::player::prepare;

    let dir = TempAppDir::new("privacy-import-sync");
    let store = dir.join("store");
    std::fs::create_dir_all(&store).unwrap();
    let damaged = b"bad\t1\tNaN\t10\n";
    let records = store.join("records.tsv");
    std::fs::write(&records, damaged).unwrap();
    let mut source = build_headless_app(&dir);
    let selection = BackupSelection::all();
    let public = source
        .export_profile_bundle_json("0.0.34", selection)
        .unwrap();
    let original_scheme = source.workbench().keymap().scheme;
    source.set_privacy_mode(true);
    source.set_locale(AppLocale::En).unwrap();
    source
        .workbench_mut()
        .set_keymap_scheme(KeymapScheme::Iina)
        .unwrap();
    let private = source
        .export_profile_bundle_json("0.0.34", selection)
        .unwrap();
    source
        .import_profile_bundle_bytes(public.as_bytes(), selection, Instant::now())
        .unwrap();
    let item = QueueItem::new(
        MediaUri::Local(dir.join("episode-01.mp4")),
        "public",
        Kind::Video,
    );
    assert!(source.push_queue_item(item.clone()));
    let queue = store.join("queue.json");
    let original = std::fs::read(&queue).unwrap();

    let (player, _rx) =
        PlaybackOrchestrator::open_window(Session::new_headless(true).unwrap(), Instant::now())
            .unwrap();
    let mut peer = shared_test_window(
        &dir,
        source.clone_workbench_for_secondary_window().workbench,
        player,
        &source.plugins().shared_host(),
        source.plugins().github_updater_handle().unwrap(),
    );
    peer.apply_startup_session_settings();
    peer.workbench.settings.window_width = Some(937.);
    let prepare_photo = |window: &mut AppModel<Session>, name: &str| {
        let path = dir.join(name);
        std::fs::write(&path, PNG_16X10).unwrap();
        let generation = window.begin_local_open(Some(path.clone()));
        let mut ready = prepare(&path, None).unwrap();
        assert!(ready.select_native_photo((16, 10)));
        assert_eq!(ready.target_uri(), Some(MediaUri::Local(path)));
        assert!(window.has_media_load_pending());
        (generation, ready)
    };

    // Both results are ready before the first privacy transition. Deliver
    // one immediately after it and hold the other across the full round trip.
    let (a, ready_a) = prepare_photo(&mut source, "old-a.png");
    let (b, ready_b) = prepare_photo(&mut peer, "old-b.png");
    let before = (source.privacy_epoch(), peer.privacy_epoch());
    let import = |source: &mut AppModel<Session>,
                  peer: &mut AppModel<Session>,
                  bundle: &str,
                  private: bool| {
        let (result, _) = source
            .import_profile_bundle_bytes(bundle.as_bytes(), selection, Instant::now())
            .unwrap();
        assert!(result.settings_changed && result.bookmarks_changed && result.presets_changed);
        let (locale, scheme) = if private {
            (AppLocale::En, KeymapScheme::Iina)
        } else {
            (AppLocale::System, original_scheme)
        };
        let written = std::fs::read(dir.join("settings.conf")).unwrap();
        let snap = source.export_workbench_sync_snapshot();
        let change = peer.apply_workbench_sync_snapshot(&snap);
        assert!(change.keymap_changed && change.locale_changed);
        assert_eq!(peer.settings().window_width, Some(937.));
        for window in [&*source, &*peer] {
            assert_eq!(window.settings().privacy_mode, private);
            assert_eq!(window.settings().locale, locale);
            assert_eq!(window.workbench().keymap().scheme, scheme);
            assert!(window.catalog().store().is_records_write_blocked());
            assert!(!window.has_media_load_pending());
        }
        assert_eq!(std::fs::read(dir.join("settings.conf")).unwrap(), written);
        assert_eq!(std::fs::read(&queue).unwrap(), original);
        snap
    };
    let private_snap = import(&mut source, &mut peer, &private, true);
    assert!(matches!(
        source.commit_prepared_local_open(a, Ok(ready_a), Instant::now()),
        MediaOpenCommit::StaleGeneration
    ));
    assert!(source.playback.session().current().is_none());
    peer.clear_queue();
    let (private_gen, private_photo) = prepare_photo(&mut source, "private.png");
    assert!(!peer.apply_workbench_sync_snapshot(&private_snap).changed);
    assert!(!source.set_privacy_mode(true).changed);
    assert_eq!(
        (source.privacy_epoch(), peer.privacy_epoch()),
        (before.0 + 1, before.1 + 1)
    );
    assert!(peer.catalog().queue_items_snapshot().is_empty());
    assert!(matches!(
        source.commit_prepared_local_open(private_gen, Ok(private_photo), Instant::now()),
        MediaOpenCommit::Opened {
            media_open_confirmed: true,
            ..
        }
    ));
    assert_eq!(
        source.playback.session().current(),
        Some(dir.join("private.png").as_path())
    );
    assert!(source.catalog().store().recent().is_empty());

    let public_snap = import(&mut source, &mut peer, &public, false);
    assert_eq!(peer.catalog().queue_items_snapshot(), vec![item]);
    assert!(matches!(
        peer.commit_prepared_local_open(b, Ok(ready_b), Instant::now()),
        MediaOpenCommit::StaleGeneration
    ));
    // No other open superseded B's request. Only the privacy transitions
    // could invalidate it, even though the final setting is public again.
    assert!(peer.playback.session().current().is_none());
    assert_eq!(
        source.playback.session().current(),
        Some(dir.join("private.png").as_path())
    );
    source.save_current_progress_sync();
    peer.save_current_progress_sync();
    assert!(peer.catalog().store().recent().is_empty());
    assert!(Store::load_from_dir(&store).recent().is_empty());

    let (fresh, ready) = prepare_photo(&mut peer, "public.png");
    assert!(!peer.apply_workbench_sync_snapshot(&public_snap).changed);
    assert!(!source.set_privacy_mode(false).changed);
    assert_eq!(
        (source.privacy_epoch(), peer.privacy_epoch()),
        (before.0 + 2, before.1 + 2)
    );
    assert!(matches!(
        peer.commit_prepared_local_open(fresh, Ok(ready), Instant::now()),
        MediaOpenCommit::Opened {
            media_open_confirmed: true,
            ..
        }
    ));
    peer.save_current_progress_sync();
    let saved = Store::load_from_dir(&store);
    assert_eq!(saved.recent(), &[MediaUri::Local(dir.join("public.png"))]);
    assert!(saved.is_records_write_blocked());
    assert_eq!(std::fs::read(records).unwrap(), damaged);
    assert_eq!(std::fs::read(queue).unwrap(), original);
    peer.playback.shutdown();
    source.playback.shutdown();
    peer.shutdown_plugins();
    source.shutdown_plugins();
}

#[test]
fn privacy_startup_and_sibling_sync_restore_the_public_queue() {
    let dir = TempAppDir::new("privacy-startup");
    let (mut app, _, store, media) = build_test_app_model(&dir);
    app.push_queue_item(QueueItem::new(
        MediaUri::Local(media),
        "before",
        Kind::Video,
    ));
    let normal = app.export_workbench_sync_snapshot();
    app.set_privacy_mode(true);
    let private = app.export_workbench_sync_snapshot();
    app.shutdown_plugins();
    drop(app);
    let (mut app, _, _, _) = build_test_app_model(&dir);
    assert!(app.settings().privacy_mode);
    for _ in 0..2 {
        app.apply_workbench_sync_snapshot(&private);
        app.clear_queue();
        app.apply_workbench_sync_snapshot(&normal);
        assert!(!app.settings().privacy_mode);
        assert_eq!(app.catalog().queue_items_snapshot().len(), 1);
    }
    assert!(
        std::fs::read_to_string(store.join("queue.json"))
            .unwrap()
            .contains("before")
    );
    app.shutdown_plugins();
}

#[test]
fn privacy_mode_keeps_queue_json_memory_only_across_mutations_and_shutdown() {
    let dir = TempAppDir::new("privacy-queue");
    let (mut app, _, store_dir, media) = build_test_app_model(&dir);
    let queue_file = store_dir.join("queue.json");

    let clip_a = dir.join("secret-a.mp4");
    let clip_b = dir.join("secret-b.mp4");
    std::fs::write(&clip_a, b"a").unwrap();
    std::fs::write(&clip_b, b"b").unwrap();

    // Enable privacy mode before any queue mutations.
    let _ = app.set_privacy_mode(true);
    assert!(app.settings().privacy_mode);

    assert!(app.push_queue_item(QueueItem::new(
        MediaUri::Local(media.clone()),
        "Active Secret",
        Kind::Video,
    )));
    assert!(app.push_queue_item(QueueItem::new(
        MediaUri::Local(clip_a.clone()),
        "Secret A",
        Kind::Video,
    )));
    let _ = app.insert_queue_next(QueueItem::new(
        MediaUri::Local(clip_b.clone()),
        "Secret B",
        Kind::Video,
    ));
    assert!(app.move_queue_item(0, 1));
    let _ = app.set_queue_order(QueueOrder::RepeatAll);
    let _ = app.cycle_queue_order();
    assert!(app.is_queue_active_for_current());
    let (_, mode_queue_changed) = app.set_playback_mode(OnEof::RepeatAll);
    assert!(mode_queue_changed);
    let imported = app.import_playlist_items(
        vec![QueueItem::new(
            MediaUri::HttpUrl("https://cdn.example/private.mp4".into()),
            "Imported",
            Kind::Video,
        )],
        0,
        false,
    );
    assert_eq!(imported.added, 1);
    assert_eq!(app.catalog().queue().len(), 4);
    assert!(
        !queue_file.exists(),
        "privacy_mode must not create queue.json on queue mutations, playback mode change, or playlist import"
    );

    // Sync progress and full shutdown must also keep queue.json untouched in privacy mode.
    app.save_current_progress_sync();
    assert!(!queue_file.exists());
    let mut coord = WindowShutdownCoordinator::default();
    assert!(app.shutdown_with_coordinator_and_persist(
        &mut coord,
        None,
        false,
        || {},
        || {},
        || {},
    ));
    assert!(
        !queue_file.exists(),
        "privacy_mode shutdown must not persist queue.json to disk"
    );

    // Disabling privacy mode restores normal queue.json persistence.
    let dir2 = TempAppDir::new("non-privacy-queue");
    let (mut app2, _, store_dir2, _) = build_test_app_model(&dir2);
    let queue_file2 = store_dir2.join("queue.json");
    assert!(app2.push_queue_item(QueueItem::new(
        MediaUri::Local(clip_a),
        "Public A",
        Kind::Video,
    )));
    assert!(queue_file2.exists());
    app2.shutdown_plugins();
}

#[test]
fn write_blocked_configs_reports_corrupt_queue_records_recent_and_import_guards_minimal() {
    use iris_core::backup::BackupSelection;

    let dir = TempAppDir::new("write-blocked-all");
    let settings_file = dir.join("settings.conf");
    let keymap_file = dir.join("keymap.json");
    let presets_file = dir.join("presets.json");
    let store_dir = dir.join("store");
    let locations_file = dir.join("locations.json");
    let plugins_dir = dir.join("plugins-v2");
    let media = dir.join("sample.mp4");
    std::fs::create_dir_all(&store_dir).unwrap();
    std::fs::write(&media, b"mp4").unwrap();

    // Corrupt presets.json, queue.json, records.tsv, and recent.tsv.
    std::fs::write(&presets_file, "{ broken presets").unwrap();
    std::fs::write(store_dir.join("queue.json"), "{ broken queue").unwrap();
    std::fs::write(store_dir.join("records.tsv"), "bad\t1\tNaN\t10\n").unwrap();
    std::fs::write(store_dir.join("recent.tsv"), [0xff, 0xfe, b'\n']).unwrap();

    let now = Instant::now();
    let wb =
        StartupWorkbench::from_paths_with_presets(settings_file.clone(), keymap_file, presets_file)
            .workbench;
    let host = Arc::new(
        PluginHost::open_in(&plugins_dir, CredentialVault::in_memory(), &[], false)
            .expect("open host"),
    );
    let gh_updater = Arc::new(iris_plugin_host::PluginUpdaterHandle::disabled());
    let (plugins, _wake) =
        PluginController::open_shared_window(Arc::clone(&host), gh_updater, &[], "graphite", now);
    let catalog = test_catalog(
        LocationStore::load_from(&locations_file),
        Store::load_from_dir(&store_dir),
    );
    let playback = PlaybackOrchestrator::new(MockAppSession::new(media), now);
    let mut app = AppModel::from_parts(playback, catalog, plugins, wb);

    let blocked = app.write_blocked_configs();
    assert!(blocked.contains(&"presets.json"), "{blocked:?}");
    assert!(blocked.contains(&"queue.json"), "{blocked:?}");
    assert!(blocked.contains(&"records.tsv"), "{blocked:?}");
    assert!(blocked.contains(&"recent.tsv"), "{blocked:?}");

    // Importing settings-only with `active_preset = minimal` while `presets.json` is write-blocked
    // must NOT clobber `active_preset` or force `WindowFrame::Frameless`.
    let settings_only_bundle = br#"{
        "schema_version": 1,
        "app_version": "0.0.30",
        "sections": {
            "settings_conf": "active_preset = minimal\nwindow_frame = standard\n"
        }
    }"#;
    let sel = BackupSelection {
        settings: true,
        keymap: false,
        bookmarks: false,
        presets: false,
    };
    let (outcome, _) = app
        .import_profile_bundle_bytes(settings_only_bundle, sel, now)
        .expect("settings-only import succeeds while presets.json is blocked");
    assert!(outcome.settings_changed);
    assert_eq!(app.settings().active_preset, "minimal");
    assert_eq!(app.settings().window_frame, WindowFrame::Standard);
    assert_eq!(Settings::load_from(&settings_file).active_preset, "minimal");

    app.shutdown_plugins();
    host.shutdown();
}

#[test]
fn folder_skip_sibling_edits_are_scoped_and_private_opens_leave_no_trace() {
    use iris_core::store::FolderSkip;
    let dir = TempAppDir::new("folder-skip-private");
    let (mut app, _, profile, media) = build_test_app_model(&dir);
    let folder = media.parent().unwrap();
    let zero = FolderSkip::default();
    let skip = FolderSkip {
        intro_seconds: 30,
        outro_seconds: 12,
    };
    let path = profile.join("folder-skips.json");
    app.finish_local_media_open(0., None);
    assert_eq!(app.current_folder_skip(), Some((folder, Some(zero))));
    assert!(!app.set_folder_skip(&folder.join("other"), zero, skip));
    assert!(!path.exists());
    assert!(app.set_folder_skip(folder, zero, skip));
    let peer = Store::load_from_dir(&profile);
    assert_eq!(peer.folder_skip(folder).unwrap(), skip);
    peer.save_folder_skip(folder, skip, zero).unwrap();
    assert!(app.refresh_folder_skip());
    assert_eq!(app.current_folder_skip(), Some((folder, Some(zero))));
    assert!(!app.set_folder_skip(folder, skip, zero));
    assert!(app.set_folder_skip(folder, zero, skip));
    let original = std::fs::read(&path).unwrap();

    app.set_privacy_mode(true);
    assert_eq!(app.current_folder_skip(), None);
    app.finish_local_media_open(0., None);
    app.playback.session_mut().commands.clear();
    app.process_session_updates(vec![SessionEvent::Position(0.)], false, Instant::now());
    assert!(app.playback.session().commands.is_empty());
    assert!(!app.set_folder_skip(folder, skip, zero));
    assert!(!app.refresh_folder_skip());
    app.set_privacy_mode(false);
    assert_eq!(app.current_folder_skip(), None);
    assert!(!app.set_folder_skip(folder, skip, zero));
    assert_eq!(std::fs::read(&path).unwrap(), original);
    app.finish_local_media_open(0., None);
    assert_eq!(app.current_folder_skip(), Some((folder, Some(skip))));
    std::fs::write(&path, b"malformed").unwrap();
    assert!(!app.set_folder_skip(folder, skip, zero));
    assert_eq!(app.current_folder_skip(), Some((folder, None)));
    assert_eq!(std::fs::read(&path).unwrap(), b"malformed");
    app.shutdown_plugins();
}

#[test]
fn folder_skip_single_and_batch_preserve_resume_until_a_real_eof() {
    use iris_core::store::FolderSkip;
    let dir = TempAppDir::new("folder-skip-resume");
    let (mut app, _, profile, media) = build_test_app_model(&dir);
    let folder = media.parent().unwrap();
    let rule = FolderSkip {
        intro_seconds: 35,
        outro_seconds: 10,
    };
    app.catalog
        .store()
        .save_folder_skip(folder, FolderSkip::default(), rule)
        .unwrap();
    let now = Instant::now();
    let generation = app.begin_local_open(Some(media.clone()));
    assert!(app.playback.accept_prepared_load(generation));
    app.finish_local_media_open(0., None);
    app.playback.session_mut().commands.clear();
    app.process_session_updates(vec![SessionEvent::Position(0.)], false, now);
    assert_eq!(app.playback.session().commands, ["SeekAbsolute(35.0)"]);
    app.playback.session_mut().state.time_pos = 67.;
    app.save_current_progress_sync();
    let resume = app.catalog.resume_for_local(true, Some(&media));
    assert_eq!(resume, 67.);

    let generation = app.begin_local_open(Some(media.clone()));
    assert!(app.playback.accept_prepared_load(generation));
    assert!(app.push_queue_item(QueueItem::new(
        MediaUri::Local(media.clone()),
        "01",
        Kind::Video
    )));
    let next = dir.join("episode-02.mp4");
    std::fs::write(&next, b"stub").unwrap();
    assert!(app.push_queue_item(QueueItem::new(
        MediaUri::Local(next.clone()),
        "02",
        Kind::Video
    )));
    app.finish_local_media_open(resume, None);
    app.playback.session_mut().commands.clear();
    for p in [0., 67., 229.8, 230.1] {
        app.playback.session_mut().state.time_pos = p;
        let report = app.process_session_updates(vec![SessionEvent::Position(p)], false, now);
        assert_eq!(report.eof_outcome, EofOutcome::None);
    }
    assert_eq!(app.playback.session().commands, ["SeekAbsolute(240.0)"]);
    assert_eq!(Store::load_from_dir(&profile).resume_path(&media), 67.);
    let report = app.process_session_updates(vec![SessionEvent::Ended(true)], false, now);
    assert_eq!(
        report.eof_outcome,
        EofOutcome::SaveAndStepNext {
            wrap: false,
            shuffle: false
        }
    );
    app.save_current_progress_sync();
    assert_eq!(Store::load_from_dir(&profile).resume_path(&media), 0.);
    assert!(matches!(
        app.step_media_with_mode(1, false, false, now),
        StepAction::OpenMediaUri { uri: MediaUri::Local(path), .. } if path == next
    ));
    assert_eq!(
        app.process_session_updates(vec![SessionEvent::Ended(true)], false, now)
            .eof_outcome,
        EofOutcome::None
    );
    app.shutdown_plugins();
}

#[test]
fn apply_plugin_playback_stopped_clears_playback_orchestrator_and_rebuilds_rows() {
    use crate::plugins::PluginSideEffect;
    use iris_core::ownership::{AutomationOutcome, ControlledStateKey};
    use iris_core::store::FolderSkip;

    let dir = TempAppDir::new("plugin-stop-model-reset");
    let (mut app, _, _, media) = build_test_app_model(&dir);
    let now = Instant::now();
    let folder = media.parent().unwrap().to_path_buf();
    let scan = iris_core::library::scan_local_or_share(&folder);
    app.catalog.set_local_directory(
        iris_core::catalog::LocalDirectory {
            folder: Some(folder.clone()),
            entries: scan.entries,
            subfolders: scan.subfolders,
        },
        &app.plugins,
        Some(&MediaUri::Local(media.clone())),
        Some(&media),
    );
    app.finish_local_media_open(0.0, None);
    assert!(app.set_folder_skip(
        &folder,
        FolderSkip::default(),
        FolderSkip {
            intro_seconds: 15,
            outro_seconds: 5,
        }
    ));
    let (auto_out, _, _) =
        app.apply_plugin_automation_command("vendor.auto", "r1", Command::SetSpeed(1.5));
    assert_eq!(auto_out, AutomationOutcome::Applied);
    assert!(app.playback().ownership().is_speed_owned_by_automation());
    assert!(app.current_folder_skip().is_some());
    assert_eq!(app.catalog().current_playable_number(), Some(1));

    // Simulate `StopPlayback` stopping session and delivering `PlaybackStopped` side effect.
    let _ = app.playback.session_mut().stop();
    app.playback.session_mut().local_path = None;
    app.apply_plugin_media_side_effect(&PluginSideEffect::PlaybackStopped, now);

    assert!(!app.playback().ownership().is_speed_owned_by_automation());
    assert!(
        !app.playback()
            .ownership()
            .is_manual_takeover(ControlledStateKey::PlaybackSpeed)
    );
    assert_eq!(app.current_folder_skip(), None);
    assert_eq!(app.catalog().current_playable_number(), None);
    app.shutdown_plugins();
}

#[test]
fn safe_mode_profile_import_preserves_plugin_theme_and_skips_plugin_preset_replay() {
    let dir = TempAppDir::new("safe-mode-import-guard");
    let settings_file = dir.join("settings.conf");
    let keymap_file = dir.join("keymap.json");
    let presets_file = dir.join("presets.json");
    let locations_file = dir.join("locations.json");
    let store_dir = dir.join("store");
    let media = dir.join("clip.mp4");
    std::fs::create_dir_all(&store_dir).unwrap();
    std::fs::write(&media, b"mp4").unwrap();

    let now = Instant::now();
    let wb =
        StartupWorkbench::from_paths_with_presets(settings_file.clone(), keymap_file, presets_file)
            .workbench;
    let safe_host = Arc::new(PluginHost::open_safe_mode(Some(dir.path.clone())));
    let (plugins, _wake) = PluginController::open_safe_mode_window(Arc::clone(&safe_host), now);
    let catalog = test_catalog(
        LocationStore::load_from(&locations_file),
        Store::load_from_dir(&store_dir),
    );
    let playback = PlaybackOrchestrator::new(MockAppSession::new(media), now);
    let mut app = AppModel::from_parts(playback, catalog, plugins, wb);
    assert!(app.is_safe_mode());

    let bundle = br#"{
        "schema_version": 1,
        "app_version": "0.0.43",
        "sections": {
            "settings_conf": "theme_id = plugin:vendor.paper\nactive_preset = plugin:vendor.work\ndisabled_plugins = vendor.foo\n"
        }
    }"#;
    let sel = iris_core::backup::BackupSelection {
        settings: true,
        keymap: false,
        bookmarks: false,
        presets: false,
    };
    let (outcome, _) = app
        .import_profile_bundle_bytes(bundle, sel, now)
        .expect("safe mode profile import succeeds");
    assert!(outcome.settings_changed);
    assert_eq!(
        Settings::load_from(&settings_file).theme_id,
        "plugin:vendor.paper",
        "Safe Mode import must NOT clobber imported plugin theme_id back to graphite"
    );
    assert_eq!(
        Settings::load_from(&settings_file).active_preset,
        "plugin:vendor.work"
    );
    assert!(
        app.workbench.pending_startup_preset.is_none(),
        "Safe Mode import must not schedule plugin preset activation"
    );

    app.shutdown_plugins();
}

#[test]
fn toggle_single_loop_never_clobbers_saved_on_eof_when_live_loop_desyncs() {
    let dir = TempAppDir::new("toggle-single-loop-desync");
    let (mut app, _, _, _) = build_test_app_model(&dir);

    let _ = app.set_playback_mode(OnEof::RepeatAll);
    assert_eq!(app.settings().on_eof, OnEof::RepeatAll);

    // Enable single loop -> saves RepeatAll as `last_non_loop_on_eof`.
    assert_eq!(app.toggle_single_loop().0, OnEof::Loop);
    assert_eq!(app.settings().on_eof, OnEof::Loop);
    assert!(app.playback_view().state().loop_file);

    // Simulate external mpv desync where live `loop_file` dropped to false while `settings.on_eof`
    // is still `OnEof::Loop`.
    app.playback.session_mut().state.loop_file = false;

    // Re-enabling single loop must NOT overwrite `last_non_loop_on_eof` with `OnEof::Loop`.
    assert_eq!(app.toggle_single_loop().0, OnEof::Loop);
    assert!(app.playback_view().state().loop_file);

    // Disabling single loop must restore `OnEof::RepeatAll` (not fall back to `OnEof::Pause`).
    assert_eq!(app.toggle_single_loop().0, OnEof::RepeatAll);
    assert_eq!(app.settings().on_eof, OnEof::RepeatAll);
    assert!(!app.playback_view().state().loop_file);

    app.shutdown_plugins();
}

#[test]
fn exclusive_playback_coordinates_two_windows_across_opens_photos_and_slow_loads() {
    use crate::plugins::PluginSideEffect;

    let now = Instant::now();
    let dir1 = TempAppDir::new("exclusive-w1");
    let dir2 = TempAppDir::new("exclusive-w2");
    let (mut w1, _, _, media1) = build_test_app_model(&dir1);
    let (mut w2, _, _, _) = build_test_app_model(&dir2);
    w1.playback.session_mut().async_pause = true;
    w2.playback.session_mut().async_pause = true;
    w1.playback.session_mut().commands.clear();
    w2.playback.session_mut().commands.clear();

    // 1. Window 1 is actively playing Video; Window 2 opens a Photo -> never claims or yields Window 1.
    assert!(w1.playback().holds_active_playback_claim());
    let photo_gen = w2.begin_local_open(Some(dir2.join("still.jpg")));
    assert!(w2.playback.accept_prepared_load(photo_gen));
    w2.playback.session_mut().kind = Some(Kind::Photo);
    w2.playback.session_mut().loaded = true;
    w2.playback.session_mut().state.paused = false;
    w2.finish_media_open();
    assert!(!w2.should_claim_playback_after_open());
    assert!(!w2.playback().holds_active_playback_claim());
    assert!(w1.playback.session().commands.is_empty());

    // 2. Window 2 opens a Video unpaused -> claims playback and silently yields Window 1.
    let vid2_gen = w2.begin_local_open(Some(dir2.join("cut-in.mp4")));
    assert!(w2.playback.accept_prepared_load(vid2_gen));
    w2.playback.session_mut().kind = Some(Kind::Video);
    w2.playback.session_mut().loaded = false;
    w2.playback.session_mut().state.paused = false;
    w2.finish_media_open();
    assert!(w2.should_claim_playback_after_open());
    assert!(w2.playback().holds_active_playback_claim());
    assert!(w1.yield_playback_to_sibling());
    assert_eq!(w1.playback.session().commands, ["SetPaused(true)"]);
    assert!(!w1.playback().holds_active_playback_claim());
    // Yielding a photo window is a no-op.
    w1.playback.session_mut().kind = Some(Kind::Photo);
    assert!(!w1.yield_playback_to_sibling());
    w1.playback.session_mut().kind = Some(Kind::Video);
    let _ = w1.process_session_updates(vec![SessionEvent::Paused(true)], false, now);

    // 3. Slow remote load on Window 1 yielded while probing stays paused on completion.
    w1.playback.session_mut().commands.clear();
    let url = MediaUri::HttpUrl("https://example.org/probe".into());
    let (remote_gen, _cancel, _slot) = w1.begin_remote_stream_open(&url);
    assert!(w1.has_media_load_pending());
    assert!(w1.yield_playback_to_sibling());
    assert!(w1.playback.accept_prepared_load(remote_gen));
    w1.cancel_in_flight_media_loads();
    // Simulate `open_remote` resetting the session to `Opening` unpaused before `finish_media_open`.
    let (remote_gen2, _cancel2, _slot2) = w1.begin_remote_stream_open(&url);
    assert!(w1.yield_playback_to_sibling());
    assert!(w1.playback.accept_prepared_load(remote_gen2));
    w1.catalog.cancel_remote_load();
    w1.playback.session_mut().kind = Some(Kind::Video);
    w1.playback.session_mut().loaded = false;
    w1.playback.session_mut().state.paused = false;
    w1.finish_media_open();
    assert_eq!(w1.playback.session().commands, ["SetPaused(true)"]);
    assert!(!w1.should_claim_playback_after_open());
    assert!(!w1.playback().holds_active_playback_claim());
    assert!(
        !w1.process_session_updates(vec![SessionEvent::Loaded], false, now)
            .became_actively_playing
    );
    let _ = w1.process_session_updates(vec![SessionEvent::Paused(true)], false, now);

    // 4. Slow plugin resolve on Window 1 yielded while resolving stays paused on `MediaOpenSucceeded`.
    w1.playback.session_mut().commands.clear();
    let _ = w1.apply_plugin_media_side_effect(&PluginSideEffect::MediaResolveStarted, now);
    // Simulate `has_media_load_pending()` being true during plugin resolve by passing `true` through
    // `begin_local_open` / `playback.yield_playback(true)`.
    assert!(w1.playback.yield_playback(true));
    w1.playback.session_mut().kind = Some(Kind::Audio);
    w1.playback.session_mut().loaded = false;
    w1.playback.session_mut().state.paused = false;
    let _ = w1.apply_plugin_media_side_effect(&PluginSideEffect::MediaOpenSucceeded, now);
    assert_eq!(w1.playback.session().commands, ["SetPaused(true)"]);
    assert!(!w1.should_claim_playback_after_open());
    assert!(
        !w1.process_session_updates(vec![SessionEvent::Loaded], false, now)
            .became_actively_playing
    );
    let _ = w1.process_session_updates(vec![SessionEvent::Paused(true)], false, now);

    // 5. Explicit new local open on Window 1 clears prior yield state and reclaims playback.
    w1.playback.session_mut().commands.clear();
    let fresh_gen = w1.begin_local_open(Some(media1));
    assert!(w1.playback.accept_prepared_load(fresh_gen));
    w1.playback.session_mut().kind = Some(Kind::Video);
    w1.playback.session_mut().loaded = false;
    w1.playback.session_mut().state.paused = false;
    w1.finish_media_open();
    assert!(w1.playback.session().commands.is_empty());
    assert!(w1.should_claim_playback_after_open());
    assert!(w1.playback().holds_active_playback_claim());

    w1.shutdown_plugins();
    w2.shutdown_plugins();
}

#[test]
fn exclusive_playback_propagates_plugin_resume_pause_toggle_and_stop_claims() {
    let dir = TempAppDir::new("exclusive-plugin");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    app.playback.session_mut().async_pause = true;
    app.playback.session_mut().state.paused = true;

    let cmd_spec = |id: &str| command_spec(id, id);
    let empty_reply = command_reply(vec![]);
    let resume_reply = command_reply(vec![HostCommand::SetPaused { paused: false }]);
    let pause_reply = command_reply(vec![HostCommand::SetPaused { paused: true }]);
    let toggle_reply = command_reply(vec![HostCommand::TogglePlayback]);
    let resume_then_pause_reply = command_reply(vec![
        HostCommand::SetPaused { paused: false },
        HostCommand::SetPaused { paused: true },
    ]);
    let double_toggle = command_reply(vec![
        HostCommand::TogglePlayback,
        HostCommand::TogglePlayback,
    ]);
    let pause_then_toggle = command_reply(vec![
        HostCommand::SetPaused { paused: true },
        HostCommand::TogglePlayback,
    ]);
    let stop_reply = command_reply(vec![HostCommand::StopPlayback]);

    let wat = build_routed_wat(
        &[
            (b"cmd_resm", &resume_reply),
            (b"cmd_paus", &pause_reply),
            (b"cmd_togl", &toggle_reply),
            (b"cmd_both", &resume_then_pause_reply),
            (b"cmd_pair", &double_toggle),
            (b"cmd_ptog", &pause_then_toggle),
            (b"cmd_stop", &stop_reply),
        ],
        &empty_reply,
    );
    let zip = package_zip(
        "demo.ctrl",
        &[Capability::ControlPlayback],
        &[
            cmd_spec("cmd_resm"),
            cmd_spec("cmd_paus"),
            cmd_spec("cmd_togl"),
            cmd_spec("cmd_both"),
            cmd_spec("cmd_pair"),
            cmd_spec("cmd_ptog"),
            cmd_spec("cmd_stop"),
        ],
        &[],
        None,
        &wat,
    );
    install_plugin_with_grants(
        &mut app,
        &dir,
        "demo.ctrl",
        &zip,
        BTreeSet::from([Capability::ControlPlayback]),
    );

    let run_cmd = |app: &mut AppModel<MockAppSession>, cmd: &str| -> crate::PluginBatchOutcome {
        app.playback.session_mut().commands.clear();
        let mut combined = app.invoke_plugin_command("demo.ctrl", cmd, Instant::now());
        wait_until(cmd, || {
            let (out, _) = app.poll_plugins(Instant::now());
            let changed = out.domain.playback_changed || !out.effects.is_empty();
            combined.merge(out);
            changed
        });
        combined
    };

    // 1. Plugin `SetPaused(false)` on paused Video claims playback and marks unpause pending.
    let res = run_cmd(&mut app, "cmd_resm");
    assert!(res.claimed_playback);
    assert!(app.playback().holds_active_playback_claim());
    assert_eq!(app.playback.session().commands, ["SetPaused(false)"]);

    // 2. Sibling yield during async unpause still pauses; stale `Paused(false)` is suppressed.
    assert!(app.yield_playback_to_sibling());
    assert!(!app.playback().holds_active_playback_claim());
    assert!(
        !app.process_session_updates(vec![SessionEvent::Paused(false)], false, Instant::now())
            .became_actively_playing
    );
    let _ = app.process_session_updates(vec![SessionEvent::Paused(true)], false, Instant::now());

    // 3. Plugin `TogglePlayback` while paused claims playback; `SetPaused(true)` does not.
    let tog = run_cmd(&mut app, "cmd_togl");
    assert!(tog.claimed_playback);
    assert!(app.playback().holds_active_playback_claim());
    let pau = run_cmd(&mut app, "cmd_paus");
    assert!(!pau.claimed_playback);
    assert!(!app.playback().holds_active_playback_claim());
    let _ = app.process_session_updates(
        vec![SessionEvent::Paused(false), SessionEvent::Paused(true)],
        false,
        Instant::now(),
    );

    // 3b. Plugin `TogglePlayback` mid-yield (while `SetPaused(true)` is still in flight)
    //     unpauses in mpv and claims playback cleanly.
    let _ = app.process_session_updates(vec![SessionEvent::Paused(false)], false, Instant::now());
    assert!(app.yield_playback_to_sibling());
    assert!(!app.playback().holds_active_playback_claim());
    let tog_mid_yield = run_cmd(&mut app, "cmd_togl");
    assert!(tog_mid_yield.claimed_playback);
    assert!(app.playback().holds_active_playback_claim());
    let _ = app.process_session_updates(
        vec![SessionEvent::Paused(true), SessionEvent::Paused(false)],
        false,
        Instant::now(),
    );
    let _ = app.process_session_updates(vec![SessionEvent::Paused(true)], false, Instant::now());

    // 4. Same-batch `[SetPaused(false), SetPaused(true)]` never claims and suppresses stale ack.
    let both = run_cmd(&mut app, "cmd_both");
    assert!(!both.claimed_playback);
    assert!(!app.playback().holds_active_playback_claim());
    assert!(
        !app.process_session_updates(vec![SessionEvent::Paused(false)], false, Instant::now())
            .became_actively_playing
    );
    let _ = app.process_session_updates(vec![SessionEvent::Paused(true)], false, Instant::now());

    // Successive commands in one poll see the prior accepted intent before
    // mpv has acknowledged it, including a target opposite the old snapshot.
    assert!(!run_cmd(&mut app, "cmd_pair").claimed_playback);
    assert_eq!(
        app.playback.session().commands,
        ["TogglePlayback", "SetPaused(true)"]
    );
    app.process_session_updates(vec![SessionEvent::Paused(true)], false, Instant::now());
    app.process_session_updates(vec![SessionEvent::Paused(false)], false, Instant::now());
    assert!(run_cmd(&mut app, "cmd_ptog").claimed_playback);
    assert_eq!(
        app.playback.session().commands,
        ["SetPaused(true)", "SetPaused(false)"]
    );
    app.process_session_updates(vec![SessionEvent::Paused(false)], false, Instant::now());

    // 5. Plugin `SetPaused(false)` on a still Photo never claims playback.
    app.playback.session_mut().kind = Some(Kind::Photo);
    let photo_res = run_cmd(&mut app, "cmd_resm");
    assert!(!photo_res.claimed_playback);
    assert!(!app.playback().holds_active_playback_claim());

    // 6. Plugin `StopPlayback` clears any pending yield/unpause claim.
    app.playback.session_mut().kind = Some(Kind::Video);
    app.playback.session_mut().state.paused = true;
    let _ = run_cmd(&mut app, "cmd_resm");
    assert_eq!(
        app.playback.playback_claim_state(),
        crate::PlaybackClaimState::UnpausePending
    );
    assert!(app.playback().holds_active_playback_claim());
    let stop = run_cmd(&mut app, "cmd_stop");
    assert!(!stop.claimed_playback);
    assert_eq!(
        app.playback.playback_claim_state(),
        crate::PlaybackClaimState::Active
    );
    assert!(!app.playback().holds_active_playback_claim());

    app.shutdown_plugins();
}

#[test]
fn app_model_syncs_last_non_loop_on_eof_and_stashes_workbench_exits() {
    use crate::plugins::WorkbenchEnterOutcome;
    use iris_core::backup::BackupSelection;

    let dir = TempAppDir::new("app-model-regressions");
    let (mut app, _, _, _) = build_test_app_model(&dir);
    let now = Instant::now();

    // 1. `last_non_loop_on_eof` stays synced across `apply_workbench_sync_snapshot`,
    //    `import_profile_bundle_bytes`, and `reset_appearance`.
    let _ = app.set_playback_mode(OnEof::Next);
    assert_eq!(app.last_non_loop_on_eof, OnEof::Next);
    let mut snap = app.export_workbench_sync_snapshot();
    snap.active_settings.on_eof = OnEof::RepeatAll;
    let _ = app.apply_workbench_sync_snapshot(&snap);
    assert_eq!(app.last_non_loop_on_eof, OnEof::RepeatAll);
    assert_eq!(app.toggle_single_loop().0, OnEof::Loop);
    assert_eq!(app.toggle_single_loop().0, OnEof::RepeatAll);

    // Import bundle setting `on_eof = shuffle` updates `last_non_loop_on_eof`.
    let bundle = br#"{
        "schema_version": 1,
        "app_version": "0.0.54",
        "sections": { "settings_conf": "on_eof = shuffle\n" }
    }"#;
    let sel = BackupSelection {
        settings: true,
        keymap: false,
        bookmarks: false,
        presets: false,
    };
    let _ = app
        .import_profile_bundle_bytes(bundle, sel, now)
        .expect("import on_eof");
    assert_eq!(app.last_non_loop_on_eof, OnEof::Shuffle);
    assert_eq!(app.toggle_single_loop().0, OnEof::Loop);
    assert_eq!(app.toggle_single_loop().0, OnEof::Shuffle);

    // 2. Internal custom workbench exit (e.g. `reset_appearance`) stashes `WorkbenchExitOutcome`
    //    so `reconcile_custom_workbench()` delivers `closed_auxiliary` and `restore_normal_size`,
    //    and uninstalling prunes `approved_custom_workbenches`.
    let wb_zip = wave3::make_workbench_zip(
        "vendor.stash-wb",
        "Stash Workbench",
        "frameless",
        [480, 320],
        true,
        None,
    );
    let pkg = dir.join("vendor.stash-wb.irisplugin");
    std::fs::write(&pkg, wb_zip).unwrap();
    review_and_approve(&mut app, pkg, "stash-wb review arrives");
    app.poll_plugins_until("stash-wb installed", |app| {
        app.plugins()
            .list()
            .iter()
            .any(|p| p.id == "vendor.stash-wb")
    });
    let prompt = match app
        .select_custom_workbench("vendor.stash-wb", Some((1280, 720)), None)
        .unwrap()
    {
        WorkbenchEnterOutcome::ConsentRequired(p) => *p,
        other => panic!("expected consent prompt, got {other:?}"),
    };
    let entered = app
        .select_custom_workbench("vendor.stash-wb", Some((1280, 720)), Some(&prompt))
        .unwrap();
    assert!(matches!(entered, WorkbenchEnterOutcome::Entered { .. }));
    let _ = app.open_auxiliary_window("inspector");
    assert!(
        app.approved_custom_workbenches
            .contains_key("vendor.stash-wb")
    );

    // `reset_appearance` exits the workbench internally and stashes its outcome.
    let _ = app.reset_appearance(now);
    assert!(app.active_custom_workbench().is_none());
    let exit = app
        .reconcile_custom_workbench()
        .expect("stashed exit outcome must be delivered by reconcile_custom_workbench");
    assert_eq!(exit.exited_plugin_id, "vendor.stash-wb");
    assert_eq!(exit.restore_normal_size, Some((1280, 720)));
    assert_eq!(exit.closed_auxiliary, vec!["inspector".to_owned()]);
    assert!(app.reconcile_custom_workbench().is_none());

    // Uninstalling prunes `approved_custom_workbenches`.
    let _ = app.uninstall_plugin("vendor.stash-wb", false, now);
    app.poll_plugins_until("stash-wb uninstalled", |app| {
        !app.plugins()
            .list()
            .iter()
            .any(|p| p.id == "vendor.stash-wb")
    });
    assert!(
        !app.approved_custom_workbenches
            .contains_key("vendor.stash-wb")
    );

    app.shutdown_plugins();
}

#[test]
fn sibling_clear_before_pause_receipt_survives_blur_and_window_shutdown() {
    let dir = TempAppDir::new("sibling-clear-paused");
    let (mut app, _, store_dir, media) = build_test_app_model(&dir);
    let uri = MediaUri::from(media);
    let now = Instant::now();
    // A removed favorite alone must not suppress this window's first progress sample.
    assert!(app.toggle_favorite(&uri));
    let mut peer = Store::load_from_dir(&store_dir);
    assert!(peer.remove_favorite(&uri));
    app.refresh_shared_stores();
    app.process_session_updates(vec![SessionEvent::Paused(true)], false, now);
    let receipt = app.flush_current_progress().unwrap().run();
    assert!(receipt.succeeded());

    // The worker committed, but its receipt is still queued when the peer clears.
    assert_eq!(peer.clear_progress().unwrap(), 1);
    app.refresh_shared_stores();
    assert!(app.catalog_mut().complete_store_flush(receipt).is_none());
    app.process_session_updates(
        vec![SessionEvent::Paused(true), SessionEvent::Position(64.5)],
        false,
        now,
    );
    assert!(app.flush_current_progress().is_none());
    let mut coordinator = WindowShutdownCoordinator::default();
    assert!(app.shutdown_with_coordinator_and_persist(
        &mut coordinator,
        None,
        false,
        || {},
        || {},
        || {},
    ));
    assert_eq!(Store::load_from_dir(&store_dir).watched_ratio(&uri), None);
}

#[test]
fn a_deferred_sibling_clear_retires_the_paused_sample_when_the_store_retries() {
    for retry in ["blur", "save", "favorite", "plugin"] {
        let dir = TempAppDir::new("sibling-clear-lock");
        let (mut app, _, store_dir, media) = build_test_app_model(&dir);
        let uri = MediaUri::from(media);
        app.process_session_updates(vec![SessionEvent::Paused(true)], false, Instant::now());
        app.save_current_progress_sync();
        let mut peer = Store::load_from_dir(&store_dir);
        assert!(peer.reset_progress(&uri).unwrap());

        // The broadcast loses a race for the lock. The next store write
        // finishes the refresh without another broadcast.
        let lock = iris_base::fs_util::lock_file(&store_dir.join("records.lock")).unwrap();
        app.refresh_shared_stores();
        assert!(app.catalog().store().is_dirty());
        drop(lock);
        match retry {
            "blur" => assert!(app.flush_current_progress().is_none()),
            "save" => app.save_current_progress_sync(),
            "favorite" => assert!(app.toggle_favorite(&uri)),
            _ => assert!(app.with_plugin_ctx(|_, ctx| ctx.store.toggle_favorite(&uri))),
        }
        assert_eq!(app.catalog().store().watched_ratio(&uri), None);
        app.persist_shutdown_state(None);
        assert_eq!(
            Store::load_from_dir(&store_dir).watched_ratio(&uri),
            None,
            "{retry}"
        );
    }
}

#[test]
fn replaying_a_plugin_queue_item_observes_a_deferred_clear_before_resolve_finishes() {
    use crate::sidebar_pages::PlaylistVirtualRow;

    let dir = TempAppDir::new("sibling-clear-queue");
    let (mut app, _, store_dir, media) = build_test_app_model(&dir);
    let pid = install_slow_source(&mut app, &dir);

    // A plugin item played first in a cut-in queue. A local video follows it.
    let first = MediaUri::Plugin {
        plugin_id: pid.into(),
        source_id: "course".into(),
        entry_id: "lesson".into(),
    };
    let uri = MediaUri::from(media);
    let now = Instant::now();
    assert!(app.push_queue_item(QueueItem::new(first.clone(), "Lesson", Kind::Video)));
    assert!(app.push_queue_item(QueueItem::new(uri.clone(), "Local", Kind::Video)));
    app.catalog
        .begin_queue_cut_in(&app.plugins, &MediaUri::from(dir.join("anchor.mp4")));
    app.catalog
        .record_media_opened(Some(first.clone()), true, None);
    let next = app.catalog.step(
        &mut app.plugins,
        app.playback.session_mut(),
        &app.workbench.settings,
        Some(&first),
        crate::catalog::StepOptions {
            delta: 1,
            wrap: false,
            shuffle: false,
        },
        now,
    );
    assert!(matches!(next, StepAction::OpenMediaUri { uri: next, .. } if next == uri));

    for previous in [true, false] {
        app.finish_media_open();
        app.process_session_updates(vec![SessionEvent::Paused(true)], false, now);
        app.save_current_progress_sync();
        assert!(
            Store::load_from_dir(&store_dir)
                .reset_progress(&uri)
                .unwrap()
        );
        let lock = iris_base::fs_util::lock_file(&store_dir.join("records.lock")).unwrap();
        app.refresh_shared_stores();
        assert!(app.catalog().store().is_dirty());
        drop(lock);

        let action = if previous {
            app.step_media(-1, false, now)
        } else {
            let key = app
                .playlist_view()
                .row_key(PlaylistVirtualRow::PlayedQueue { played_index: 0 })
                .unwrap();
            app.replay_queue_item(&key, now).unwrap()
        };
        assert!(matches!(action, StepAction::PluginPlaylist(_)));
        assert!(app.plugins().has_pending_resolve());
        assert_eq!(app.catalog().store().watched_ratio(&uri), None);
        assert!(app.flush_current_progress().is_none());
        app.cancel_in_flight_media_loads();
    }
    app.persist_shutdown_state(None);
    assert_eq!(Store::load_from_dir(&store_dir).watched_ratio(&uri), None);
}

#[test]
fn clearing_an_unflushed_first_play_retires_the_live_sample() {
    for saved_by_sibling in [false, true] {
        let dir = TempAppDir::new("clear-live-first-play");
        let (mut app, _, store_dir, media) = build_test_app_model(&dir);
        let uri = MediaUri::from(media);
        let now = Instant::now();
        app.process_session_updates(vec![SessionEvent::Paused(false)], false, now);
        app.process_session_updates(vec![SessionEvent::Position(65.5)], false, now);
        assert!(app.catalog().store().watched().is_some());
        if saved_by_sibling {
            let mut sibling = Store::load_from_dir(&store_dir);
            assert!(sibling.remember(&uri, 34., 240., false));
            sibling.save();
        }
        assert_eq!(
            app.catalog_mut().clear_progress().unwrap(),
            usize::from(saved_by_sibling)
        );
        assert!(app.catalog().store().watched().is_none());
        app.process_session_updates(vec![SessionEvent::Paused(true)], false, now);
        assert!(app.flush_current_progress().is_none());
        app.persist_shutdown_state(None);
        assert_eq!(Store::load_from_dir(&store_dir).watched_ratio(&uri), None);
    }
}

#[test]
fn cleared_progress_accepts_a_settled_seek_resume_playback_tick_or_new_media() {
    let dir = TempAppDir::new("cleared-progress");
    let (mut app, _, store_dir, media) = build_test_app_model(&dir);
    let uri = MediaUri::from(media);
    let now = Instant::now();
    app.process_session_updates(vec![SessionEvent::Paused(true)], false, now);
    app.save_current_progress_sync();
    assert!(app.catalog_mut().reset_progress(&uri).unwrap());
    app.process_session_updates(vec![SessionEvent::Seek], false, now);
    app.save_current_progress_sync();
    assert_eq!(Store::load_from_dir(&store_dir).watched_ratio(&uri), None);
    app.process_session_updates(vec![SessionEvent::Position(64.5)], false, now);
    app.save_current_progress_sync();
    assert_eq!(Store::load_from_dir(&store_dir).resume(&uri), 64.5);

    assert_eq!(app.catalog_mut().clear_progress().unwrap(), 1);
    app.process_session_updates(vec![SessionEvent::Paused(false)], false, now);
    app.save_current_progress_sync();
    assert_eq!(app.catalog_mut().clear_progress().unwrap(), 1);
    app.process_session_updates(vec![SessionEvent::Position(72.)], false, now);
    app.save_current_progress_sync();
    assert_eq!(Store::load_from_dir(&store_dir).resume(&uri), 72.);

    assert!(app.catalog_mut().reset_progress(&uri).unwrap());
    let next = dir.join("episode-02.mp4");
    app.playback.session_mut().local_path = Some(next.clone());
    app.finish_media_open();
    app.save_current_progress_sync();
    assert_eq!(Store::load_from_dir(&store_dir).resume_path(&next), 72.);
}

#[test]
fn a_resume_and_pause_in_one_batch_restore_cleared_progress_only_after_movement() {
    let dir = TempAppDir::new("progress-brief-resume");
    let (mut app, _, store_dir, media) = build_test_app_model(&dir);
    let uri = MediaUri::from(media);
    let now = Instant::now();
    app.playback.session_mut().async_pause = true;
    app.process_session_updates(vec![SessionEvent::Paused(true)], false, now);
    app.save_current_progress_sync();
    assert!(app.catalog_mut().reset_progress(&uri).unwrap());

    let mut brief_play = |position| {
        assert!(app.playback.toggle_pause().claimed_playback);
        assert!(!app.playback.toggle_pause().claimed_playback);
        let report = app.process_session_updates(
            vec![
                SessionEvent::Paused(false),
                SessionEvent::Position(position),
                SessionEvent::Paused(true),
            ],
            false,
            now,
        );
        assert!(!report.became_actively_playing);
        let flush = app.flush_current_progress();
        assert_eq!(report.should_flush_progress, flush.is_some());
        flush
    };
    assert!(brief_play(64.5).is_none());
    let receipt = brief_play(65.).unwrap().run();
    assert!(app.catalog_mut().complete_store_flush(receipt).is_none());
    assert_eq!(Store::load_from_dir(&store_dir).resume(&uri), 65.);
}

#[test]
fn event_driven_progress_persistence_zero_steady_writes_and_flushes_on_all_boundaries() {
    use std::time::Duration;

    let dir = TempAppDir::new("event-driven-progress");
    let (mut app, _, store_dir, media) = build_test_app_model(&dir);
    let records_file = store_dir.join("records.tsv");
    let now = Instant::now();
    app.playback.session_mut().state.duration = 240.0;
    app.playback.session_mut().state.time_pos = 0.0;
    app.playback.session_mut().state.paused = false;
    app.playback.session_mut().state.ended = false;

    // 1. Steady-state playback ticks across 30s produce ZERO `records.tsv` writes.
    for sec in 1..=30 {
        let report = app.process_session_updates(
            vec![SessionEvent::Position(sec as f64)],
            false,
            now + Duration::from_secs(sec),
        );
        assert!(!report.should_flush_progress);
        assert_eq!(report.eof_outcome, EofOutcome::None);
    }
    assert!(
        !records_file.exists(),
        "steady playback must perform 0 records.tsv writes"
    );
    assert!(!app.catalog().store().is_dirty());

    // 2. Pause triggers an async flush persisting 30.0s.
    let pause_report = app.process_session_updates(
        vec![SessionEvent::Paused(true)],
        false,
        now + Duration::from_secs(31),
    );
    assert!(pause_report.should_flush_progress);
    let pause_intent = app
        .flush_current_progress()
        .expect("pause must schedule async StoreFlushIntent");
    let pause_receipt = pause_intent.run();
    assert!(pause_receipt.succeeded());
    assert!(
        app.catalog_mut()
            .complete_store_flush(pause_receipt)
            .is_none()
    );
    assert_eq!(Store::load_from_dir(&store_dir).resume_path(&media), 30.0);

    // 3. Redundant window blur immediately after pause performs 0 writes.
    assert!(app.flush_current_progress().is_none());

    // 4. Unpause + steady playback to 48s triggers 0 writes; window blur flushes 48.0s.
    assert!(
        !app.process_session_updates(
            vec![SessionEvent::Paused(false)],
            false,
            now + Duration::from_secs(32),
        )
        .should_flush_progress
    );
    for sec in 31..=48 {
        assert!(
            !app.process_session_updates(
                vec![SessionEvent::Position(sec as f64)],
                false,
                now + Duration::from_secs(sec + 2),
            )
            .should_flush_progress
        );
    }
    assert_eq!(Store::load_from_dir(&store_dir).resume_path(&media), 30.0);
    let blur_intent = app
        .flush_current_progress()
        .expect("window blur must schedule async StoreFlushIntent");
    let blur_receipt = blur_intent.run();
    assert!(blur_receipt.succeeded());
    assert!(
        app.catalog_mut()
            .complete_store_flush(blur_receipt)
            .is_none()
    );
    assert_eq!(Store::load_from_dir(&store_dir).resume_path(&media), 48.0);

    // 5. Seek flushes settled post-seek position (92.0s) without flushing stale pre-seek (55.0s).
    assert!(
        !app.process_session_updates(
            vec![SessionEvent::Position(55.0), SessionEvent::Seek],
            false,
            now + Duration::from_secs(60),
        )
        .should_flush_progress
    );
    assert_eq!(Store::load_from_dir(&store_dir).resume_path(&media), 48.0);
    let seek_report = app.process_session_updates(
        vec![SessionEvent::Position(92.0)],
        false,
        now + Duration::from_secs(61),
    );
    assert!(seek_report.should_flush_progress);
    let seek_intent = app
        .flush_current_progress()
        .expect("settled seek must schedule async StoreFlushIntent");
    let seek_receipt = seek_intent.run();
    assert!(seek_receipt.succeeded());
    assert!(
        app.catalog_mut()
            .complete_store_flush(seek_receipt)
            .is_none()
    );
    assert_eq!(Store::load_from_dir(&store_dir).resume_path(&media), 92.0);

    // 6. File switch / open-next flushes synchronously before replacing media.
    assert!(
        !app.process_session_updates(
            vec![SessionEvent::Position(105.0)],
            false,
            now + Duration::from_secs(75),
        )
        .should_flush_progress
    );
    assert_eq!(Store::load_from_dir(&store_dir).resume_path(&media), 92.0);
    app.save_current_progress_sync();
    assert_eq!(Store::load_from_dir(&store_dir).resume_path(&media), 105.0);

    // 7. EOF flushes synchronously and clears the completed video's resume point.
    let eof_report = app.process_session_updates(
        vec![SessionEvent::Ended(true)],
        false,
        now + Duration::from_secs(80),
    );
    assert_ne!(eof_report.eof_outcome, EofOutcome::None);
    assert!(!eof_report.should_flush_progress);
    app.save_current_progress_sync();
    assert_eq!(Store::load_from_dir(&store_dir).resume_path(&media), 0.0);

    // 8. Playback stop (`StopPlayback` / `stop_active_playback`) persists current position.
    let _ = app.process_session_updates(
        vec![SessionEvent::Ended(false), SessionEvent::Position(77.0)],
        false,
        now + Duration::from_secs(90),
    );
    assert_eq!(Store::load_from_dir(&store_dir).resume_path(&media), 0.0);
    app.save_current_progress_sync();
    assert_eq!(Store::load_from_dir(&store_dir).resume_path(&media), 77.0);

    // 9. Window close / app quit flushes latest steady-state progress synchronously.
    assert!(
        !app.process_session_updates(
            vec![SessionEvent::Position(111.0)],
            false,
            now + Duration::from_secs(120),
        )
        .should_flush_progress
    );
    assert_eq!(Store::load_from_dir(&store_dir).resume_path(&media), 77.0);
    let mut coord = WindowShutdownCoordinator::default();
    assert!(app.shutdown_with_coordinator_and_persist(
        &mut coord,
        None,
        false,
        || {},
        || {},
        || {},
    ));
    assert_eq!(Store::load_from_dir(&store_dir).resume_path(&media), 111.0);
}

#[test]
fn temporary_speed_boost_preserves_persisted_baseline_speed_and_persists_new_settings() {
    use crate::playback::SpeedBoostInputOutcome;
    use iris_core::keymap::HeldKey;
    use iris_core::preset::PresetCaptureScope;
    use iris_core::settings::{HoldSpeedBoostRate, Settings};

    let dir = TempAppDir::new("temp-speed-boost-baseline");
    let (mut app, settings_file, _, _) = build_test_app_model(&dir);
    let now = Instant::now();

    // 1. Default playback settings leave hold-right boost disabled and rate at 3x.
    assert!(!app.settings().hold_right_speed_boost);
    assert_eq!(
        app.settings().hold_speed_boost_rate,
        HoldSpeedBoostRate::Three
    );

    // Toggling and selecting rate persist cleanly to `settings.conf`.
    assert!(app.workbench_mut().set_hold_right_speed_boost(true).changed);
    assert!(
        app.workbench_mut()
            .set_hold_speed_boost_rate(HoldSpeedBoostRate::TwoPointFive)
            .changed
    );
    let saved_opts = Settings::load_from(&settings_file);
    assert!(saved_opts.hold_right_speed_boost);
    assert_eq!(
        saved_opts.hold_speed_boost_rate,
        HoldSpeedBoostRate::TwoPointFive
    );

    // 2. Configure remembered baseline speed `1.25x` and engage temporary `2.5x` boost.
    app.playback_mut().session_mut().loaded = true;
    app.playback_mut().session_mut().kind = Some(Kind::Video);
    app.playback_mut().session_mut().state.paused = false;
    let (out, wb) = app.set_speed(1.25);
    assert!(out.error.is_none());
    assert!(wb.changed);
    assert_eq!(app.playback().session().state().speed, 1.25);

    let key = HeldKey::from_parts("d", false, false, false, false);
    let (engaged, err) = app
        .playback_mut()
        .on_hold_speed_boost_key_down(key, HoldSpeedBoostRate::TwoPointFive);
    assert!(err.is_none());
    assert_eq!(
        engaged,
        SpeedBoostInputOutcome::BoostEngaged {
            rate: HoldSpeedBoostRate::TwoPointFive,
        }
    );
    assert_eq!(app.playback().session().state().speed, 2.5);
    assert_eq!(app.playback().effective_baseline_speed(), 1.25);

    // 3. Capturing a workspace preset while temporary boost is held records `1.25x`, NOT `2.5x`.
    let scope = PresetCaptureScope {
        layout: false,
        playback: true,
        window_size: false,
        plugins: false,
    };
    let saved_id = save_test_preset(&mut app, "Boost Safe", "", scope, None);
    let captured = app.find_preset(&saved_id).expect("saved preset present");
    assert_eq!(captured.playback.as_ref().and_then(|p| p.speed), Some(1.25));
    // Saving switched onto the new preset (speed 1.25x), superseding the temporary boost.
    assert!(!app.playback().is_temporary_speed_boost_active());
    assert_eq!(app.playback().session().state().speed, 1.25);

    // 4. Switch back to default preset (so baseline speed persistence is active), set 1.25x,
    //    re-engage temporary 2.5x boost, and shut down while active: `persist_shutdown_state`
    //    must persist exact baseline `1.25x`, never `2.5x`, and clear the active boost cleanly.
    let _ = app.playback_mut().on_speed_boost_key_up("d");
    assert!(app.switch_preset("default", None, now).is_some());
    assert!(app.set_speed(1.25).0.error.is_none());
    let key2 = HeldKey::from_parts("d", false, false, false, false);
    let (engaged2, err2) = app
        .playback_mut()
        .on_hold_speed_boost_key_down(key2, HoldSpeedBoostRate::TwoPointFive);
    assert!(err2.is_none());
    assert_eq!(
        engaged2,
        SpeedBoostInputOutcome::BoostEngaged {
            rate: HoldSpeedBoostRate::TwoPointFive,
        }
    );
    assert_eq!(app.playback().session().state().speed, 2.5);
    app.shutdown_plugins();
    app.persist_shutdown_state(None);
    assert!(!app.playback().is_temporary_speed_boost_active());
    assert_eq!(app.playback().session().state().speed, 1.25);
    let reloaded = Settings::load_from(&settings_file);
    assert_eq!(reloaded.speed, Some(1.25));
    assert!(reloaded.hold_right_speed_boost);
    assert_eq!(
        reloaded.hold_speed_boost_rate,
        HoldSpeedBoostRate::TwoPointFive
    );
}

#[test]
fn audio_checks_keep_the_requested_values_after_a_sibling_commits_first() {
    let dir = TempAppDir::new("audio-checks");
    let (mut a, path, _, media) = build_test_app_model(&dir);
    let mut b = shared_test_window(
        &dir,
        a.clone_workbench_for_secondary_window().workbench,
        PlaybackOrchestrator::new(MockAppSession::new(media), Instant::now()),
        &a.plugins().shared_host(),
        a.plugins().github_updater_handle().unwrap(),
    );
    let values = |s: &Settings| {
        [
            s.volume_boost,
            s.audio_pitch_correction,
            s.audio_normalize_downmix,
            s.audio_lfe_downmix,
        ]
    };
    let defaults = values(a.settings());
    for requested in [defaults.map(|v| !v), defaults] {
        let [boost, pitch, normalize, lfe] = requested;
        let apply = |app: &mut AppModel<MockAppSession>| {
            [
                app.set_volume_boost(boost),
                app.set_audio_pitch_correction(pitch),
                app.set_audio_normalize_downmix(normalize),
                app.set_audio_lfe_downmix(lfe),
            ]
        };
        let start = a.playback.session().commands.len();
        for (out, change) in apply(&mut a) {
            assert!(out.error.is_none() && change.changed);
        }
        assert_eq!(
            &a.playback.session().commands[start..],
            [
                format!("SetVolumeBoost({boost})"),
                format!("SetAudioPitchCorrection({pitch})"),
                format!("SetAudioNormalizeDownmix({normalize})"),
                format!("SetAudioDownmixLevels({lfe})"),
            ]
        );
        assert!(
            b.apply_workbench_sync_snapshot(&a.export_workbench_sync_snapshot())
                .changed
        );
        for (out, change) in apply(&mut b) {
            assert!(out.error.is_none() && !change.changed);
        }
        for state in [a.settings(), b.settings(), &Settings::load_from(&path)] {
            assert_eq!(values(state), requested);
        }
    }
}

#[test]
fn toggle_volume_boost_persists_setting_raises_ceiling_to_200_and_clamps_on_disable() {
    use iris_core::settings::{BOOST_MAX_VOLUME, DEFAULT_MAX_VOLUME, Settings};

    assert_eq!(BOOST_MAX_VOLUME, 200.0);
    let dir = TempAppDir::new("volume-boost-toggle");
    let (mut app, settings_file, _, _) = build_test_app_model(&dir);
    let now = Instant::now();

    assert!(!app.settings().volume_boost);
    assert_eq!(app.settings().max_volume(), DEFAULT_MAX_VOLUME);

    // 1. Toggling on persists `volume_boost = true` and expands mpv ceiling to 200%.
    let (on_out, on_wb) = app.set_volume_boost(true);
    assert!(on_out.error.is_none());
    assert!(on_wb.changed);
    assert!(app.settings().volume_boost);
    assert_eq!(app.settings().max_volume(), BOOST_MAX_VOLUME);
    assert_eq!(
        app.playback().session().state().max_volume,
        BOOST_MAX_VOLUME
    );
    assert!(Settings::load_from(&settings_file).volume_boost);

    // 2. Volume can now exceed 150% up to 200%, and clamps at 200%.
    assert!(app.playback_mut().set_volume(180.0, now).error.is_none());
    assert_eq!(app.playback().session().state().volume, 180.0);
    assert!(app.playback_mut().set_volume(240.0, now).error.is_none());
    assert_eq!(app.playback().session().state().volume, BOOST_MAX_VOLUME);

    // 3. Toggling off persists `volume_boost = false` and clamps volume back to 100%.
    let (off_out, off_wb) = app.set_volume_boost(false);
    assert!(off_out.error.is_none());
    assert!(off_wb.changed);
    assert!(!app.settings().volume_boost);
    assert_eq!(app.settings().max_volume(), DEFAULT_MAX_VOLUME);
    assert_eq!(app.playback().session().state().volume, DEFAULT_MAX_VOLUME);
    assert!(!Settings::load_from(&settings_file).volume_boost);
}

#[test]
fn toggle_volume_boost_clamps_the_remembered_pair_independently_of_live_playback() {
    let dir = TempAppDir::new("volume-boost-live");
    let (mut app, path, _, _) = build_test_app_model(&dir);
    let now = Instant::now();
    assert!(app.set_volume_boost(true).0.error.is_none());
    assert!(app.set_volume(180.0, now).0.error.is_none());
    assert!(app.toggle_mute().0.error.is_none());
    assert!(app.playback_mut().set_volume(20.0, now).error.is_none());
    assert!(app.set_volume_boost(false).0.error.is_none());

    let saved = Settings::load_from(&path);
    assert_eq!((saved.volume, saved.muted), (Some(100.0), true));
    let live = app.playback().session().state();
    assert_eq!((live.volume, live.muted), (20.0, false));
}

#[test]
fn global_memory_persists_playback_subtitles_and_photo_prefs_across_restart() {
    use iris_core::photo::PhotoBackground;
    use iris_core::settings::SlideshowInterval;

    let dir = TempAppDir::new("global-memory-roundtrip");
    let (mut app, settings_file, _, media_file) = build_test_app_model(&dir);
    let now = Instant::now();

    // Seed subtitle tracks: 1 = English, 2 = Japanese, 3 = Traditional Chinese.
    app.playback_mut().session_mut().state.tracks = vec![
        Track {
            id: 1,
            kind: TrackKind::Sub,
            title: "English".into(),
            lang: "en".into(),
            codec: "subrip".into(),
            selected: false,
            external: false,
            external_path: None,
            is_text_codec: true,
        },
        Track {
            id: 2,
            kind: TrackKind::Sub,
            title: "Japanese".into(),
            lang: "ja".into(),
            codec: "subrip".into(),
            selected: false,
            external: false,
            external_path: None,
            is_text_codec: true,
        },
        Track {
            id: 3,
            kind: TrackKind::Sub,
            title: "繁體中文".into(),
            lang: "zh".into(),
            codec: "subrip".into(),
            selected: false,
            external: false,
            external_path: None,
            is_text_codec: true,
        },
    ];

    // 1. Speed (immediate), volume (deferred -> flushed), and mute (immediate).
    let (sp_out, sp_wb) = app.set_speed(1.5);
    assert!(sp_out.error.is_none());
    assert!(sp_wb.changed && !sp_wb.deferred_save);
    assert_eq!(Settings::load_from(&settings_file).speed, Some(1.5));

    let (vol_out, vol_wb) = app.set_volume(62.0, now);
    assert!(vol_out.error.is_none());
    assert!(vol_wb.changed && vol_wb.deferred_save);
    assert!(app.workbench().has_deferred_save());
    assert!(!app.workbench().settings_save_pending());

    let (mute_out, mute_wb) = app.toggle_mute();
    assert!(mute_out.error.is_none());
    assert!(mute_wb.changed && !mute_wb.deferred_save);
    // Immediate save also flushes pending deferred volume cleanly.
    assert!(!app.workbench().has_deferred_save());
    let saved_audio = Settings::load_from(&settings_file);
    assert_eq!(saved_audio.volume, Some(62.0));
    assert!(saved_audio.muted);

    // 2. Subtitle track selection auto-syncs `sub_lang`, ignores non-mapped languages,
    //    cycling settles `sub_lang` via `process_session_updates`, and hiding saves `sub_visible = false`.
    let (en_out, en_wb) = app.select_subtitle(1);
    assert!(en_out.error.is_none());
    assert!(en_wb.changed);
    assert_eq!(app.settings().sub_lang, SubLang::En);
    assert!(app.settings().sub_visible);
    assert!(
        app.playback()
            .session()
            .commands
            .iter()
            .any(|c| c == "slang:En")
    );
    assert_eq!(Settings::load_from(&settings_file).sub_lang, SubLang::En);

    // Selecting Japanese keeps `sub_lang` at English.
    let (ja_out, _) = app.select_subtitle(2);
    assert!(ja_out.error.is_none());
    assert_eq!(app.settings().sub_lang, SubLang::En);

    // Cycling subtitle track and settling on track 3 (`zh` + `"繁體中文"`) syncs `SubLang::ZhHant`.
    let (cyc_out, _) = app.cycle_subtitle_track();
    assert!(cyc_out.error.is_none());
    for tr in &mut app.playback_mut().session_mut().state.tracks {
        tr.selected = tr.id == 3;
    }
    let report =
        app.process_session_updates(vec![SessionEvent::SubtitleTrack("3".into())], false, now);
    assert!(report.workbench_synced);
    assert_eq!(app.settings().sub_lang, SubLang::ZhHant);
    assert_eq!(
        Settings::load_from(&settings_file).sub_lang,
        SubLang::ZhHant
    );

    // Hiding subtitles remembers `sub_visible = false`.
    let (hide_out, hide_wb) = app.toggle_subtitles();
    assert!(hide_out.error.is_none());
    assert!(hide_wb.changed);
    assert!(!app.settings().sub_visible);
    assert!(!Settings::load_from(&settings_file).sub_visible);

    // 3. Photo & slideshow preferences persist immediately.
    app.playback_mut().session_mut().kind = Some(Kind::Photo);
    let bg_wb = app.set_photo_background(PhotoBackground::Checker).unwrap();
    assert!(bg_wb.changed);
    assert!(app.workbench_mut().set_photo_keep_view(true).changed);
    assert!(
        app.workbench_mut()
            .set_slideshow_interval(SlideshowInterval::Sec10)
            .changed
    );
    assert!(app.workbench_mut().set_slideshow_shuffle(true).changed);

    // 4. Cold relaunch restores EVERY remembered dimension onto a brand-new session in exact order
    //    (`SetVolume` BEFORE `SetMute(true)` so mute is never accidentally cleared).
    let startup = StartupWorkbench::from_paths(settings_file.clone(), dir.join("keymap.json"));
    let (plugins, _) = PluginController::open_shared_window(
        app.plugins().shared_host(),
        Arc::new(iris_plugin_host::PluginUpdaterHandle::disabled()),
        &startup.settings().disabled_plugins,
        &startup.settings().theme_id,
        now,
    );
    let mut fresh_session = MockAppSession::new(media_file);
    fresh_session.state.volume = 100.0;
    fresh_session.state.muted = false;
    fresh_session.state.speed = 1.0;
    fresh_session.state.subs_visible = true;
    let mut relaunched = AppModel::from_parts(
        PlaybackOrchestrator::new(fresh_session, now),
        test_catalog(
            LocationStore::default(),
            Store::load_from_dir(&dir.join("store-relaunch")),
        ),
        plugins,
        startup.workbench,
    );
    relaunched.apply_startup_session_settings();

    let st = relaunched.playback().session().state();
    assert_eq!(st.volume, 62.0);
    assert!(st.muted);
    assert_eq!(st.speed, 1.5);
    assert!(!st.subs_visible);
    assert_eq!(
        relaunched.playback().session().photo_background,
        PhotoBackground::Checker
    );
    assert!(relaunched.settings().photo_keep_view);
    assert_eq!(
        relaunched.settings().slideshow_interval,
        SlideshowInterval::Sec10
    );
    assert!(relaunched.settings().slideshow_shuffle);
    assert_eq!(relaunched.settings().sub_lang, SubLang::ZhHant);

    let cmds = &relaunched.playback().session().commands;
    let vol_pos = cmds.iter().position(|c| c == "SetVolume(62.0)").unwrap();
    let mute_pos = cmds.iter().position(|c| c == "SetMute(true)").unwrap();
    assert!(vol_pos < mute_pos, "SetVolume must precede SetMute(true)");
    assert!(cmds.iter().any(|c| c == "SetSpeed(1.50)"));
    assert!(cmds.iter().any(|c| c == "SetSubVisibility(false)"));
    assert!(cmds.iter().any(|c| c == "init_photo_bg:Checker"));

    relaunched.shutdown_plugins();
    app.shutdown_plugins();
}

#[test]
fn global_memory_multi_window_a3_syncs_baseline_without_mutating_open_sibling() {
    for close_a_first in [true, false] {
        check_global_memory_and_shutdown(close_a_first);
    }
}

fn check_global_memory_and_shutdown(close_a_first: bool) {
    use iris_core::photo::PhotoBackground;
    use iris_core::settings::{AlwaysOnTopMode, SlideshowInterval};

    let dir = TempAppDir::new("global-memory-a3");
    let settings_file = dir.join("settings.conf");
    let startup = StartupWorkbench::from_paths(settings_file.clone(), dir.join("keymap.json"));
    let host = Arc::new(
        PluginHost::open_in(
            &dir.join("plugins-v2"),
            CredentialVault::in_memory(),
            &[],
            false,
        )
        .unwrap(),
    );
    let updater = Arc::new(iris_plugin_host::PluginUpdaterHandle::disabled());
    let now = Instant::now();
    let make_window = |wb, name| {
        let media = dir.join(name);
        std::fs::write(&media, b"stub").unwrap();
        let mut window = shared_test_window(
            &dir,
            wb,
            PlaybackOrchestrator::new(MockAppSession::new(media), now),
            &host,
            &updater,
        );
        window.apply_startup_session_settings();
        window
    };
    let mut win_a = make_window(startup.workbench, "a.mp4");
    let mut win_b = make_window(
        win_a.clone_workbench_for_secondary_window().workbench,
        "b.mp4",
    );
    let sess_b = win_b.playback_mut().session_mut();
    sess_b.state.speed = 1.0;
    sess_b.state.volume = 100.0;
    sess_b.state.muted = false;
    sess_b.state.subs_visible = true;
    sess_b.state.loop_file = true;
    sess_b.commands.clear();

    let open = !win_b.settings().directory_open;
    win_a
        .workbench_mut()
        .set_docked_directory_open(open)
        .unwrap();
    win_a
        .workbench_mut()
        .set_always_on_top_mode(AlwaysOnTopMode::Always);

    // Window A updates remembered playback & photo preferences (including a deferred volume edit).
    assert!(win_a.set_speed(1.75).0.error.is_none());
    assert!(win_a.toggle_subtitles().0.error.is_none());
    assert!(win_a.toggle_mute().0.error.is_none());
    win_a.playback_mut().session_mut().kind = Some(Kind::Photo);
    win_a.set_photo_background(PhotoBackground::Light).unwrap();
    let _ = win_a.workbench_mut().set_photo_keep_view(true);
    let _ = win_a
        .workbench_mut()
        .set_slideshow_interval(SlideshowInterval::Sec3);
    let _ = win_a.workbench_mut().set_slideshow_shuffle(true);
    // Deferred volume edit (keeps muted = false since volume > 0).
    let (_, vol_wb) = win_a.set_volume(45.0, now);
    assert!(vol_wb.deferred_save);

    // Sync Window A -> Window B: Window B inherits all baselines WITHOUT touching its live session!
    let snap = win_a.export_workbench_sync_snapshot();
    let delta = win_b.apply_workbench_sync_snapshot(&snap);
    assert!(delta.changed);
    assert_eq!(win_b.settings().speed, Some(1.75));
    assert_eq!(win_b.settings().volume, Some(45.0));
    assert!(!win_b.settings().muted);
    assert!(!win_b.settings().sub_visible);
    assert_eq!(win_b.settings().photo_background, PhotoBackground::Light);
    assert!(win_b.settings().photo_keep_view);
    assert_eq!(win_b.settings().slideshow_interval, SlideshowInterval::Sec3);
    assert!(win_b.settings().slideshow_shuffle);
    // Live session of Window B stays completely untouched (A3)!
    assert!(win_b.playback().session().commands.is_empty());
    assert_eq!(win_b.playback().session().state().speed, 1.0);
    assert_eq!(win_b.playback().session().state().volume, 100.0);
    assert!(win_b.playback().session().state().subs_visible);
    assert!(win_b.playback().session().state().loop_file);

    assert_eq!(win_b.settings().directory_open, !open);
    assert_eq!(win_b.settings().always_on_top_mode, AlwaysOnTopMode::Never);
    assert_eq!(win_a.settings().always_on_top_mode, AlwaysOnTopMode::Always);
    // Apply the cloned baseline to C's actual playback session.
    let win_c = make_window(
        win_b.clone_workbench_for_secondary_window().workbench,
        "c.mp4",
    );
    let state_c = win_c.playback().session().state();
    assert_eq!(state_c.speed, 1.75);
    assert_eq!(state_c.volume, 45.0);
    assert!(!state_c.muted && !state_c.subs_visible);
    assert_eq!(win_c.settings().photo_background, PhotoBackground::Light);
    assert!(win_c.settings().photo_keep_view);
    assert_eq!(win_c.settings().slideshow_interval, SlideshowInterval::Sec3);
    assert!(win_c.settings().slideshow_shuffle);
    win_c.shutdown_plugins();

    // Both are individual closes. Each may save its own geometry, while
    // neither may save the other window's live overrides as preferences.
    let close = |window: &mut AppModel<MockAppSession>, width| {
        assert!(window.shutdown_with_coordinator_and_persist(
            &mut WindowShutdownCoordinator::default(),
            Some(WindowStateSnapshot {
                normal_size: Some((width, 700.0)),
                ..Default::default()
            }),
            true,
            || {},
            || {},
            || {},
        ));
        let saved = Settings::load_from(&settings_file);
        assert_eq!(saved.window_width, Some(width));
        assert_eq!(saved.directory_open, open);
        assert_eq!(saved.always_on_top_mode, AlwaysOnTopMode::Always);
        assert_eq!(saved.speed, Some(1.75));
        assert_eq!(saved.volume, Some(45.0));
        assert!(!saved.muted);
    };
    if close_a_first {
        close(&mut win_a, 1230.0);
        close(&mut win_b, 1100.0);
    } else {
        close(&mut win_b, 1100.0);
        close(&mut win_a, 1230.0);
    }
    let on_disk = Settings::load_from(&settings_file);
    assert!(!on_disk.sub_visible);
    assert_eq!(on_disk.photo_background, PhotoBackground::Light);
    assert!(on_disk.photo_keep_view);
    assert_eq!(on_disk.slideshow_interval, SlideshowInterval::Sec3);
    assert!(on_disk.slideshow_shuffle);
    host.shutdown();
}

#[test]
fn portable_profile_import_copies_and_reloads_all_stores_in_memory_without_touching_source() {
    use iris_core::bookmarks::PinnedBookmark;
    use iris_core::keymap::{Keymap, KeymapScheme};
    use iris_core::locale::{AppLocale, UiLocale};
    use iris_core::portable_import::{
        PORTABLE_IMPORT_STATE_FILE, PortableImportError, PortableProfileFile,
        detect_startup_import_in, probe_portable_import_in,
    };
    use iris_core::preset::{PresetManager, PresetOrigin, WorkspacePreset};
    use iris_core::store::{FolderSkip, QueueStore};

    let dir = TempAppDir::new("portable-import-reload");
    let standard_dir = dir.join("standard");
    let portable_dir = dir.join("portable_data");
    let media_dir = dir.join("media");
    std::fs::create_dir_all(&standard_dir).unwrap();
    std::fs::create_dir_all(&portable_dir).unwrap();
    std::fs::create_dir_all(&media_dir).unwrap();

    // Populate a rich standard profile.
    let std_settings = Settings {
        theme_id: "daylight".into(),
        window_frame: WindowFrame::Frameless,
        locale: AppLocale::En,
        volume: Some(65.0),
        speed: Some(1.25),
        sub_visible: false,
        ..Settings::default()
    };
    std_settings
        .save_to(&standard_dir.join("settings.conf"))
        .unwrap();

    let mut std_km = Keymap::default();
    std_km.scheme = KeymapScheme::Iina;
    std_km.overrides.insert("play_pause".into(), "p".into());
    std_km.save_to(&standard_dir.join("keymap.json")).unwrap();

    let mut std_presets = PresetManager::load_from(&standard_dir.join("presets.json"));
    std_presets
        .save_custom(WorkspacePreset {
            id: "desk".into(),
            name: "Desk".into(),
            description: "Imported desk".into(),
            origin: PresetOrigin::Custom,
            layout: None,
            playback: None,
            plugins: None,
            open_source: None,
        })
        .unwrap();

    let mut std_loc = LocationStore::load_from(&standard_dir.join("locations.json"));
    std_loc
        .add_bookmark(PinnedBookmark {
            id: "bm-imported".into(),
            name: "Media".into(),
            uri: MediaUri::Local(media_dir.clone()),
            folder_id: None,
        })
        .unwrap();

    let clip = MediaUri::parse("https://example.com/episode1.mp4");
    let mut std_store = Store::load_from_dir(&standard_dir);
    std_store.toggle_favorite(&clip);
    std_store.remember(&clip, 95.0, 300.0, false);
    std_store.push_recent_with_title(&clip, Some("Episode 1"));
    std_store.save();
    std_store
        .save_folder_skip(
            &media_dir,
            FolderSkip::default(),
            FolderSkip {
                intro_seconds: 88,
                outro_seconds: 92,
            },
        )
        .unwrap();

    let mut std_queue = iris_core::catalog::PlayQueue::new();
    std_queue.set_order(QueueOrder::RepeatAll);
    std_queue.push(QueueItem::new(clip.clone(), "Episode 1", Kind::Video));
    let mut std_qstore = QueueStore::load_from(&standard_dir.join("queue.json"));
    std_qstore.sync_from_queue(&std_queue).unwrap();

    let ann = serde_json::json!({
        "https://example.com/episode1.mp4": {
            "rating": 5,
            "color": "green",
            "rejected": false,
            "markers": {}
        }
    });
    std::fs::write(standard_dir.join("annotations.json"), ann.to_string()).unwrap();

    // Also place noise files that must never be copied.
    std::fs::create_dir_all(standard_dir.join("logs")).unwrap();
    std::fs::write(standard_dir.join("logs/iris.log"), b"log").unwrap();
    std::fs::write(standard_dir.join("credential_index.json"), b"{}").unwrap();

    // Boot a fresh headless AppModel backed by `portable_dir` (idle window).
    let now = Instant::now();
    let startup = StartupWorkbench::from_paths(
        portable_dir.join("settings.conf"),
        portable_dir.join("keymap.json"),
    );
    let (wb, locations) = startup.into_parts();
    let host = Arc::new(
        PluginHost::open_in(&portable_dir, CredentialVault::in_memory(), &[], false).unwrap(),
    );
    let (plugins, _) = PluginController::open_shared_window(
        host,
        Arc::new(iris_plugin_host::PluginUpdaterHandle::disabled()),
        &wb.settings().disabled_plugins,
        &wb.settings().theme_id,
        now,
    );
    let mut sess = MockAppSession::new(media_dir.join("idle.mp4"));
    sess.loaded = false;
    sess.local_path = None;
    sess.kind = None;
    let mut app = AppModel::from_parts(
        PlaybackOrchestrator::new(sess, now),
        test_catalog(locations, Store::load_from_dir(&portable_dir)),
        plugins,
        wb,
    );
    app.set_system_locale_tag(Some("zh-CN".into()));
    assert_eq!(app.active_ui_locale(), UiLocale::ZhHans);
    let candidate = detect_startup_import_in(&standard_dir, &portable_dir).unwrap();

    // Run portable profile import and verify live in-memory reload!
    let (outcome, _) = app
        .import_portable_profile_from(&candidate, now, |_| {})
        .expect("portable import succeeds");
    assert_eq!(
        outcome.report.copied_files,
        PortableProfileFile::ALL.to_vec()
    );
    assert!(outcome.settings_changed);
    assert!(outcome.bookmarks_changed);
    assert!(outcome.presets_changed);
    assert!(outcome.store_changed);
    assert!(outcome.queue_changed);
    assert!(outcome.folder_skips_changed);
    assert!(outcome.workbench.theme_changed);
    assert!(outcome.workbench.keymap_changed);
    assert!(outcome.workbench.locale_changed);

    assert_eq!(app.settings().theme_id, "daylight");
    assert_eq!(app.settings().window_frame, WindowFrame::Frameless);
    assert_eq!(app.active_ui_locale(), UiLocale::En);
    assert_eq!(app.workbench().keymap().scheme, KeymapScheme::Iina);
    assert_eq!(
        app.workbench()
            .keymap()
            .overrides
            .get("play_pause")
            .map(String::as_str),
        Some("p")
    );
    assert!(app.workbench().presets().get("desk").is_some());
    assert_eq!(app.catalog().bookmarks().len(), 1);
    assert_eq!(app.catalog().bookmarks()[0].id, "bm-imported");
    assert!(app.catalog().store().is_favorite(&clip));
    assert_eq!(app.catalog().store().resume(&clip), 95.0);
    assert_eq!(app.catalog().store().recent().len(), 1);
    assert_eq!(
        app.catalog()
            .store()
            .annotations(&clip)
            .map(|a| (a.rating, a.color)),
        Some((5, Some(ColorLabel::Green)))
    );
    assert_eq!(app.catalog().queue().len(), 1);
    assert_eq!(app.catalog().queue().order(), QueueOrder::RepeatAll);
    assert_eq!(
        app.catalog().store().folder_skip(&media_dir).unwrap(),
        FolderSkip {
            intro_seconds: 88,
            outro_seconds: 92,
        }
    );
    // Idle session received startup baselines from imported settings.
    assert_eq!(app.playback().session().state().volume, 65.0);
    assert_eq!(app.playback().session().state().speed, 1.25);
    assert!(!app.playback().session().state().subs_visible);
    assert!(
        app.playback()
            .session()
            .commands
            .iter()
            .any(|c| c == "SetVolume(65.0)")
    );
    assert!(
        app.playback()
            .session()
            .commands
            .iter()
            .any(|c| c == "SetSpeed(1.25)")
    );
    assert!(
        app.playback()
            .session()
            .commands
            .iter()
            .any(|c| c == "SetSubVisibility(false)")
    );
    // Marker recorded and transients skipped.
    assert!(portable_dir.join(PORTABLE_IMPORT_STATE_FILE).is_file());
    assert!(!portable_dir.join("logs").exists());
    assert!(!portable_dir.join("credential_index.json").exists());
    assert_eq!(detect_startup_import_in(&standard_dir, &portable_dir), None);
    // Original source still intact.
    assert_eq!(
        Settings::load_from(&standard_dir.join("settings.conf")).theme_id,
        "daylight"
    );

    // Fail-closed: if a target store is write-blocked, import refuses without mutating anything.
    let blocked_portable = dir.join("portable_blocked");
    std::fs::create_dir_all(&blocked_portable).unwrap();
    std::fs::write(blocked_portable.join("keymap.json"), "{ corrupt").unwrap();
    let blocked_startup = StartupWorkbench::from_paths(
        blocked_portable.join("settings.conf"),
        blocked_portable.join("keymap.json"),
    );
    let (blocked_wb, blocked_loc) = blocked_startup.into_parts();
    let blocked_host = Arc::new(
        PluginHost::open_in(&blocked_portable, CredentialVault::in_memory(), &[], false).unwrap(),
    );
    let (blocked_plugins, _) = PluginController::open_shared_window(
        blocked_host,
        Arc::new(iris_plugin_host::PluginUpdaterHandle::disabled()),
        &blocked_wb.settings().disabled_plugins,
        &blocked_wb.settings().theme_id,
        now,
    );
    let mut blocked_app = AppModel::from_parts(
        PlaybackOrchestrator::new(MockAppSession::new(media_dir.join("b.mp4")), now),
        test_catalog(blocked_loc, Store::load_from_dir(&blocked_portable)),
        blocked_plugins,
        blocked_wb,
    );
    let blocked_candidate = probe_portable_import_in(&standard_dir, &blocked_portable).unwrap();
    let err = blocked_app
        .import_portable_profile_from(&blocked_candidate, now, |_| {})
        .unwrap_err();
    assert_eq!(
        err,
        PortableImportError::TargetWriteBlocked(vec!["keymap.json"])
    );
    assert_eq!(blocked_app.settings().theme_id, "graphite");
    assert!(!blocked_portable.join("settings.conf").exists());
    assert_eq!(
        std::fs::read_to_string(blocked_portable.join("keymap.json")).unwrap(),
        "{ corrupt"
    );

    blocked_app.shutdown_plugins();
    app.shutdown_plugins();
}

#[test]
fn imported_profile_bundle_reconciles_session_baselines_and_clears_automation_speed() {
    use iris_core::backup::BackupSelection;
    use iris_core::ownership::{AutomationOutcome, AutomationOwner, ControlledStateKey};
    use iris_core::photo::PhotoBackground;

    let dir = TempAppDir::new("import-session-baseline");
    let (mut source, _, _, _) = build_test_app_model(&dir);
    source
        .workbench
        .commit_settings_edit(crate::workbench::PersistMode::Immediate, |s| {
            s.photo_background = PhotoBackground::Checker;
            s.audio_device = "wasapi/speakers".into();
            s.volume = Some(44.0);
            s.muted = true;
            s.sub_visible = false;
            s.speed = Some(1.75);
        });
    let custom_bundle = source
        .export_profile_bundle_json("0.0.39", BackupSelection::default())
        .unwrap();

    source
        .workbench
        .commit_settings_edit(crate::workbench::PersistMode::Immediate, |s| {
            s.photo_background = PhotoBackground::Dark;
            s.audio_device = String::new();
            s.volume = None;
            s.muted = false;
            s.sub_visible = true;
            s.speed = None;
        });
    let default_bundle = source
        .export_profile_bundle_json("0.0.39", BackupSelection::default())
        .unwrap();
    source.shutdown_plugins();

    let target_dir = TempAppDir::new("import-session-baseline-target");
    let (mut app, _, _, media) = build_test_app_model(&target_dir);
    app.playback.session_mut().state.speed = 1.0;

    // Simulate a plugin automation speed override (`1.0 -> 1.25`), stashing `speed_before_automation = Some(1.0)`.
    {
        let (session, mut control) = app.playback.session_and_ownership_mut();
        let (res, exec) = control.apply(
            session,
            AutomationOwner::new("demo.auto", "r1"),
            ControlledStateKey::PlaybackSpeed,
            Command::SetSpeed(1.25),
        );
        assert_eq!(res, AutomationOutcome::Applied);
        exec.unwrap();
    }
    assert!(app.playback.is_speed_owned_by_automation());
    assert_eq!(app.playback.effective_baseline_speed(), 1.0);
    app.playback.session_mut().commands.clear();

    // 1. Importing `custom_bundle` reconciles live session baselines and clears `speed_before_automation`.
    let now = Instant::now();
    app.import_profile_bundle_bytes(custom_bundle.as_bytes(), BackupSelection::default(), now)
        .unwrap();
    assert_eq!(
        app.playback.session().photo_background,
        PhotoBackground::Checker
    );
    assert_eq!(app.playback.session().state.volume, 44.0);
    assert!(app.playback.session().state.muted);
    assert!(!app.playback.session().state.subs_visible);
    assert_eq!(app.playback.session().state.speed, 1.75);
    assert!(!app.playback.is_speed_owned_by_automation());
    assert_eq!(app.playback.effective_baseline_speed(), 1.75);
    assert!(
        app.playback
            .session()
            .commands
            .contains(&"SetAudioDevice(wasapi/speakers)".to_owned())
    );

    // Opening the next media item must preserve the imported `1.75x` rather than clobbering back to `1.0x`.
    let generation = app.begin_local_open(Some(media.clone()));
    assert!(app.playback.accept_prepared_load(generation));
    app.finish_local_media_open(0.0, None);
    assert_eq!(app.playback.session().state.speed, 1.75);

    // 2. While idle, importing `default_bundle` (`volume: None`, `speed: None`, `audio_device: ""`)
    //    resets volume to 100.0, mute to false, subs_visible to true, audio_device to "auto", and speed to 1.0.
    app.playback.stop_to_idle().unwrap();
    app.playback.session_mut().commands.clear();
    app.import_profile_bundle_bytes(default_bundle.as_bytes(), BackupSelection::default(), now)
        .unwrap();
    assert_eq!(
        app.playback.session().photo_background,
        PhotoBackground::Dark
    );
    assert_eq!(app.playback.session().state.volume, 100.0);
    assert!(!app.playback.session().state.muted);
    assert!(app.playback.session().state.subs_visible);
    assert_eq!(app.playback.session().state.speed, 1.0);
    assert!(
        app.playback
            .session()
            .commands
            .contains(&"SetAudioDevice(auto)".to_owned())
    );

    app.shutdown_plugins();
}

#[test]
fn plugin_control_playback_seek_interrupts_folder_intro_skip() {
    use iris_core::store::FolderSkip;

    let dir = TempAppDir::new("plugin-seek-interrupts-intro-skip");
    let (mut app, _, _, media) = build_test_app_model(&dir);
    let folder = media.parent().unwrap();
    app.catalog
        .store()
        .save_folder_skip(
            folder,
            FolderSkip::default(),
            FolderSkip {
                intro_seconds: 30,
                outro_seconds: 10,
            },
        )
        .unwrap();

    let empty_reply = command_reply(Vec::new());
    let seek_reply = command_reply(vec![HostCommand::SeekAbsolute { seconds: 5.0 }]);
    let wat = build_routed_wat(&[(b"cmd_seek", &seek_reply)], &empty_reply);
    let zip = package_zip(
        "demo.seeker",
        &[Capability::ControlPlayback],
        &[command_spec("cmd_seek", "Seek 5s")],
        &[],
        None,
        &wat,
    );
    install_plugin_with_grants(
        &mut app,
        &dir,
        "demo.seeker",
        &zip,
        BTreeSet::from([Capability::ControlPlayback]),
    );

    // Open local video from position 0.0 so `FolderPlayback` arms `opening = true`.
    let generation = app.begin_local_open(Some(media));
    assert!(app.playback.accept_prepared_load(generation));
    app.finish_local_media_open(0.0, None);
    app.playback.session_mut().commands.clear();

    // Dispatch an explicit plugin seek (`SeekAbsolute(5.0)`) before the first `Position` tick.
    let _ = app.invoke_plugin_command("demo.seeker", "cmd_seek", Instant::now());
    wait_until("cmd_seek", || {
        let (out, _) = app.poll_plugins(Instant::now());
        out.domain.playback_changed
    });
    assert_eq!(app.playback.session().commands, ["SeekAbsolute(5.0)"]);

    // Subsequent `Position(5.2)` must NOT jump to `30.0s` because the explicit plugin seek
    // cancelled `FolderPlayback` intro-skip (`opening = false`).
    app.playback.session_mut().commands.clear();
    app.process_session_updates(vec![SessionEvent::Position(5.2)], false, Instant::now());
    assert!(
        app.playback.session().commands.is_empty(),
        "folder intro-skip must not override an explicit plugin seek, got {:?}",
        app.playback.session().commands
    );

    app.shutdown_plugins();
}

#[test]
fn timeline_levels_do_not_require_or_authorize_a_workbench() {
    use iris_core::player::AudioAnalysisMode::{Levels, Off, Spectrum};
    let dir = TempAppDir::new("timeline-levels");
    let (mut app, ..) = build_test_app_model(&dir);
    app.workbench.settings.timeline_curve = true;
    app.set_audio_analysis_mode(Off, true);
    assert_eq!(app.playback.session().analysis, Levels);
    app.set_audio_analysis_mode(Spectrum, true);
    assert_eq!(app.playback.session().analysis, Levels);
    app.set_audio_analysis_mode(Levels, false);
    assert_eq!(app.playback.session().analysis, Off);
    app.workbench.settings.timeline_curve = false;
    app.set_audio_analysis_mode(Off, true);
    assert_eq!(app.playback.session().analysis, Off);
    app.workbench.settings.timeline_curve = true;
    app.set_privacy_mode(true);
    app.set_audio_analysis_mode(Off, true);
    assert_eq!(app.playback.session().analysis, Off);
}
