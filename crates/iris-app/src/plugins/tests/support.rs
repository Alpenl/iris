//! Shared rigs for plugin controller tests: temp dirs, fake player, app rig, Wat/zip builders and a loopback media server.

use std::io::{Cursor, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use futures::channel::mpsc::UnboundedReceiver;
use iris_api::v2::Capability;
use iris_api::{CommandSpec, UiThemeSpec};
use iris_core::media_uri::MediaUri;
use iris_core::player::{
    Chapter, Command as PlayerCommand, ExternalTrack, MonitorLutFilter, PlaybackState,
    PlayerActionError, ScopedPlayback, SessionEvent,
};
use iris_core::settings::Settings;
use iris_core::store::Store;
use iris_core::vault::CredentialVault;
use iris_plugin_host::{PluginHost, PluginStatus};

use crate::playback::{PlayerProgress, SessionPort};
use crate::plugins::{
    ActiveSource, PluginBatchOutcome, PluginContext, PluginController, PluginSideEffect,
};

pub(super) struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("iris-app-test-{label}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        Self(iris_core::library::safe_resolve_path(&dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[track_caller]
pub(super) fn wait_until(label: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for {label}");
        thread::sleep(Duration::from_millis(5));
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum RecordedOp {
    Execute(String),
    OpenScoped { uri: MediaUri, resume: f64 },
    SetPrivate(bool),
    Stop,
    ReleaseScoped,
    SetTimeline { owner: String, count: usize },
    AttachTrack(String),
    RevokeTracks(String),
    SetLut(bool),
    FlushDeferred,
}

pub(super) struct FakePlayer {
    pub state: PlaybackState,
    pub loaded: bool,
    pub seekable: Option<bool>,
    pub local_path: Option<PathBuf>,
    pub uri: Option<MediaUri>,
    pub title: Option<String>,
    pub share_identity: bool,
    pub scoped: Option<Arc<ScopedPlayback>>,
    pub progress: Option<PlayerProgress>,
    pub fail_execute: Option<PlayerActionError>,
    pub fail_open_scoped: bool,
    pub fail_timeline: bool,
    pub fail_attach: bool,
    pub fail_lut: bool,
    pub ops: Vec<RecordedOp>,
}

impl Default for FakePlayer {
    fn default() -> Self {
        Self {
            state: PlaybackState {
                duration: 120.0,
                time_pos: 12.5,
                ..Default::default()
            },
            loaded: true,
            seekable: Some(true),
            local_path: None,
            uri: None,
            title: None,
            share_identity: true,
            scoped: None,
            progress: None,
            fail_execute: None,
            fail_open_scoped: false,
            fail_timeline: false,
            fail_attach: false,
            fail_lut: false,
            ops: Vec::new(),
        }
    }
}

impl FakePlayer {
    /// Mirrors `Session::apply(&SessionEvent::Loaded)` for `PluginScoped` playback,
    /// promoting `loaded = true` and installing initial `ScopedPlayback.chapters`.
    pub fn simulate_loaded(&mut self) {
        self.loaded = true;
        if let Some(scoped) = &self.scoped
            && let Some((_, chapters)) = &scoped.chapters
        {
            self.state.chapters = chapters.clone();
            self.state.current_chapter = self
                .state
                .chapters
                .iter()
                .rposition(|c| c.time <= self.state.time_pos)
                .map_or(-1, |v| v as i64);
        }
    }
}

impl SessionPort for FakePlayer {
    type Update = SessionEvent;

    fn apply_update<'a>(&mut self, event: &'a SessionEvent) -> Option<&'a SessionEvent> {
        self.state.observe_transport(event);
        match event {
            SessionEvent::Position(position) => self.state.time_pos = *position,
            SessionEvent::Ended(ended) => self.state.ended = *ended,
            SessionEvent::Paused(paused) => self.state.paused = *paused,
            _ => {}
        }
        Some(event)
    }

    fn kind(&self) -> Option<iris_core::library::Kind> {
        Some(iris_core::library::Kind::Video)
    }

    fn current(&self) -> Option<&Path> {
        self.local_path.as_deref()
    }

    fn current_media_uri(&self) -> Option<MediaUri> {
        self.uri.clone()
    }

    fn current_title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    fn may_share_current_identity(&self) -> bool {
        self.share_identity
    }

    fn state(&self) -> &PlaybackState {
        &self.state
    }

    fn seekable(&self) -> Option<bool> {
        self.seekable
    }

    fn is_loaded(&self) -> bool {
        self.loaded
    }

    fn has_scoped_stream(&self) -> bool {
        self.scoped.is_some()
    }

    fn progress(&self) -> Option<PlayerProgress> {
        self.progress.clone()
    }

    fn execute(
        &mut self,
        command: PlayerCommand,
    ) -> anyhow::Result<iris_core::player::TransportEffect> {
        use iris_core::player::{SeekStatus, TransportEffect};
        let plugin_timeline = self.scoped.as_ref().is_some_and(|s| s.chapters.is_some());
        let Some(command) = self.state.resolve_chapter_command(command, plugin_timeline) else {
            return Ok(TransportEffect::None);
        };
        let effect = command.transport_effect();
        let label = match command {
            PlayerCommand::TogglePlayback => "TogglePlayback".into(),
            PlayerCommand::SetSpeed(s) => format!("SetSpeed({s})"),
            PlayerCommand::SeekAbsolute(s) => format!("SeekAbsolute({s})"),
            PlayerCommand::SeekRelative(s) => format!("SeekRelative({s})"),
            PlayerCommand::SetVolume(v) => format!("SetVolume({v})"),
            PlayerCommand::ToggleMute => "ToggleMute".into(),
            PlayerCommand::SetAbLoop { start, end } => format!("SetAbLoop({start},{end})"),
            PlayerCommand::ClearAbLoop => "ClearAbLoop".into(),
            _ => "Command".into(),
        };
        self.ops.push(RecordedOp::Execute(label));
        if let Some(err) = self.fail_execute {
            return Err(anyhow::Error::new(err));
        }
        match effect {
            TransportEffect::Seek => self.state.seek_status = SeekStatus::AwaitingSeek,
            _ => self.state.track_submission(&command, self.ops.len() as u64),
        }
        Ok(effect)
    }

    fn open_scoped(
        &mut self,
        scoped: Arc<ScopedPlayback>,
        uri: MediaUri,
        _settings: &Settings,
        start: iris_core::player::ScopedStart,
    ) -> anyhow::Result<()> {
        if self.fail_open_scoped {
            return Err(anyhow::anyhow!("simulated open_scoped failure"));
        }
        if let Some((_, chapters)) = &scoped.chapters
            && (chapters.len() > 1000
                || !chapters.iter().all(|c| c.time.is_finite() && c.time >= 0.)
                || !chapters.windows(2).all(|w| w[0].time < w[1].time))
        {
            return Err(anyhow::anyhow!("invalid timeline"));
        }
        self.ops.push(RecordedOp::OpenScoped {
            uri: uri.clone(),
            resume: start.position,
        });
        self.state.reset_transport();
        self.state.paused = start.paused;
        self.state.is_live = scoped.is_live;
        // Mirrors real `Session::open_scoped` -> `PlayerMachine::begin_load`.
        self.loaded = false;
        self.state.chapters.clear();
        self.state.current_chapter = -1;
        self.title = Some(scoped.title.clone());
        self.scoped = Some(scoped);
        self.uri = Some(uri);
        Ok(())
    }

    fn set_private_identity(&mut self, private: bool) {
        self.share_identity = !private;
        self.ops.push(RecordedOp::SetPrivate(private));
    }

    fn stop(&mut self) -> anyhow::Result<()> {
        if let Some(s) = self.scoped.take() {
            s.stream.stop();
        }
        self.loaded = false;
        self.state.chapters.clear();
        self.state.current_chapter = -1;
        self.ops.push(RecordedOp::Stop);
        Ok(())
    }

    fn release_scoped(&mut self) {
        if let Some(s) = self.scoped.take() {
            s.stream.stop();
        }
        self.ops.push(RecordedOp::ReleaseScoped);
    }

    fn set_plugin_timeline(&mut self, owner: String, chapters: &[Chapter]) -> anyhow::Result<()> {
        self.ops.push(RecordedOp::SetTimeline {
            owner,
            count: chapters.len(),
        });
        if self.fail_timeline
            || !self.loaded
            || chapters.len() > 1000
            || !chapters.iter().all(|c| c.time.is_finite() && c.time >= 0.)
            || !chapters.windows(2).all(|w| w[0].time < w[1].time)
        {
            return Err(anyhow::anyhow!("invalid timeline"));
        }
        self.state.chapters = chapters.to_vec();
        Ok(())
    }

    fn attach_plugin_track(&mut self, track: Arc<dyn ExternalTrack>) -> anyhow::Result<()> {
        self.ops
            .push(RecordedOp::AttachTrack(track.label().to_owned()));
        if self.fail_attach {
            return Err(anyhow::anyhow!("attach rejected"));
        }
        Ok(())
    }

    fn revoke_plugin_tracks(&mut self, owner: &str) {
        self.ops.push(RecordedOp::RevokeTracks(owner.to_owned()));
    }

    fn set_monitor_lut(&mut self, filter: Option<Arc<dyn MonitorLutFilter>>) -> anyhow::Result<()> {
        self.ops.push(RecordedOp::SetLut(filter.is_some()));
        if self.fail_lut {
            return Err(anyhow::anyhow!("lut rejected"));
        }
        Ok(())
    }

    fn flush_deferred(&mut self) {
        self.ops.push(RecordedOp::FlushDeferred);
    }
}

pub(super) struct AppRig {
    pub dir: TempDir,
    pub ctrl: PluginController,
    pub wake_rx: UnboundedReceiver<()>,
    pub player: FakePlayer,
    pub store: Store,
    pub settings: Settings,
    pub active_source: ActiveSource,
}

impl AppRig {
    pub fn new(label: &str) -> Self {
        let dir = TempDir::new(label);
        let host =
            PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).expect("host");
        let now = Instant::now();
        let (ctrl, wake_rx) = PluginController::open_window(host, &[], "graphite", now);
        Self::with_window(dir, ctrl, wake_rx)
    }

    pub fn sibling(&self) -> Self {
        let (ctrl, wake_rx) = PluginController::open_shared_window(
            self.ctrl.shared_host(),
            self.ctrl.github_updater_handle().unwrap().clone(),
            &[],
            "graphite",
            Instant::now(),
        );
        Self::with_window(TempDir::new("sibling"), ctrl, wake_rx)
    }

    fn with_window(dir: TempDir, ctrl: PluginController, wake_rx: UnboundedReceiver<()>) -> Self {
        let store = Store::load_from_dir(&dir.0);
        Self {
            dir,
            ctrl,
            wake_rx,
            player: FakePlayer::default(),
            store,
            settings: Settings::default(),
            active_source: ActiveSource::Local,
        }
    }

    pub fn confirm_loaded(&mut self) -> bool {
        self.player.simulate_loaded();
        let mut report = crate::playback::PlaybackEventReport::default();
        report.changes.loaded = true;
        report.changes.loaded_or_reconfigured = true;
        self.ctrl
            .confirm_new_stream_item(&mut self.player, &mut report)
            .is_some()
    }

    pub fn retry(&mut self) -> Option<PluginBatchOutcome> {
        self.ctrl.retry_stream(
            PluginContext {
                player: &mut self.player,
                store: &mut self.store,
                settings: &self.settings,
                active_source: &mut self.active_source,
                ownership: None,
            },
            Instant::now(),
        )
    }

    pub fn poll(&mut self, now: Instant) -> PluginBatchOutcome {
        self.ctrl.poll(
            PluginContext {
                player: &mut self.player,
                store: &mut self.store,
                settings: &self.settings,
                active_source: &mut self.active_source,
                ownership: None,
            },
            now,
        )
    }

    /// Installs `bytes` through Host Permission Review and waits until the plugin is
    /// registered in the catalog (typically `Dormant` for Wasm plugins, `Ready` for declarative).
    pub fn install_zip_dormant(&mut self, name: &str, bytes: &[u8]) {
        let pkg_path = self.dir.0.join(format!("{name}.irisplugin"));
        std::fs::write(&pkg_path, bytes).unwrap();
        let out = self.ctrl.review_package_path(pkg_path);
        assert!(out.effects.iter().any(|e| matches!(
            e,
            PluginSideEffect::ShowToast { message, is_error: false } if message.contains("正在验证")
        )));
        wait_until("package review sheet", || {
            let _ = self.poll(Instant::now());
            self.ctrl.review_summary().is_some()
        });
        let approve = self.ctrl.approve_host_consent();
        assert!(approve.domain.consent_changed);
        wait_until("plugin installed", || {
            let _ = self.poll(Instant::now());
            !self.ctrl.has_host_consent()
                && self.ctrl.list().iter().any(|p| {
                    p.id == name && matches!(p.status, PluginStatus::Dormant | PluginStatus::Ready)
                })
        });
    }

    pub fn install_zip(&mut self, name: &str, bytes: &[u8]) {
        self.install_zip_dormant(name, bytes);
        if !self.ctrl.window().is_ready(name) {
            let _ = self.ctrl.activate_plugin(name, &self.player, &self.store);
        }
        wait_until("plugin ready", || {
            let live_ready = self.ctrl.window().is_ready(name);
            let _ = self.poll(Instant::now());
            live_ready
                && !self.ctrl.has_host_consent()
                && self
                    .ctrl
                    .list()
                    .iter()
                    .any(|p| p.id == name && p.status == PluginStatus::Ready)
        });
    }

    pub fn authorize_loopback_origin(&mut self, plugin_id: &str, cmd_id: &str) {
        let _ = self.ctrl.invoke_command(
            PluginContext {
                player: &mut self.player,
                store: &mut self.store,
                settings: &self.settings,
                active_source: &mut self.active_source,
                ownership: None,
            },
            plugin_id,
            cmd_id,
            Instant::now(),
        );
        wait_until("origin prompt", || {
            let _ = self.poll(Instant::now());
            self.ctrl.origin_summary().is_some()
        });
        let origin_id = self.ctrl.origin_summary().unwrap().id;
        assert!(self.ctrl.toggle_insecure_auth(origin_id));
        let _ = self.ctrl.approve_host_consent();
        wait_until("origin granted acked by guest", || {
            let _ = self.poll(Instant::now());
            !self.ctrl.has_host_consent()
                && self
                    .ctrl
                    .window()
                    .active_modal()
                    .is_some_and(|(p, m)| p == plugin_id && m.id == "origin_ack")
        });
        self.ctrl.window.dismiss_modal(plugin_id);
        self.ctrl.modal.on_cancel();
    }
}

impl Drop for AppRig {
    fn drop(&mut self) {
        self.ctrl.shutdown();
    }
}

/// Builds a Wasm module matching ordered substring rules `(needle_8_bytes, reply_template)` on `iris_on_event`.
///
/// Repeated needles yield successive replies, then keep yielding the last reply.
/// Supports dynamic placeholders so parallel tests never depend on global `NEXT_HANDLE` values:
/// - `{{REQ}}`: echoes `"request_id":"<digits>"` from the incoming `HostEvent` JSON
/// - `{{SAVE_REQ}}`: records the incoming `"request_id":"<digits>"` and emits nothing
/// - `{{SAVED_REQ}}`: replays the previously recorded `"request_id"`
/// - `{{GRANT}}`: replays `"grant":"<digits>"` captured from `HostEvent::OriginGranted`
pub(super) fn build_routed_wat(rules: &[(&[u8; 8], &str)], fallback_json: &str) -> String {
    enum Seg {
        Lit(u32, u32),
        EchoReq,
        SaveReq,
        SavedReq,
        Grant,
    }

    let mut data_defs = String::new();
    let mut flags = String::new();
    let mut match_arms = String::new();
    // Keep large multi-page response templates away from the guest request,
    // response and saved-ID scratch space in the first two Wasm pages.
    let mut offset = 2 * 65536_u32;
    let encode_bytes = |s: &str| s.bytes().map(|b| format!("\\{b:02x}")).collect::<String>();

    let mut add_lit = |s: &str| -> (u32, u32) {
        if s.is_empty() {
            return (offset, 0);
        }
        let encoded = encode_bytes(s);
        let cur = offset;
        data_defs.push_str(&format!("(data (i32.const {cur}) \"{encoded}\")\n"));
        offset += (s.len() as u32 + 16) & !7;
        (cur, s.len() as u32)
    };

    let parse_template = |tpl: &str, add_lit: &mut dyn FnMut(&str) -> (u32, u32)| -> Vec<Seg> {
        let tokens = [
            ("{{REQ}}", 0u8),
            ("{{SAVE_REQ}}", 1u8),
            ("{{SAVED_REQ}}", 2u8),
            ("{{GRANT}}", 3u8),
        ];
        let mut segs = Vec::new();
        let mut rest = tpl;
        while !rest.is_empty() {
            let next = tokens
                .iter()
                .filter_map(|(tok, kind)| rest.find(tok).map(|pos| (pos, *tok, *kind)))
                .min_by_key(|(pos, _, _)| *pos);
            match next {
                Some((pos, tok, kind)) => {
                    if pos > 0 {
                        let (off, len) = add_lit(&rest[..pos]);
                        segs.push(Seg::Lit(off, len));
                    }
                    segs.push(match kind {
                        0 => Seg::EchoReq,
                        1 => Seg::SaveReq,
                        2 => Seg::SavedReq,
                        _ => Seg::Grant,
                    });
                    rest = &rest[pos + tok.len()..];
                }
                None => {
                    let (off, len) = add_lit(rest);
                    segs.push(Seg::Lit(off, len));
                    break;
                }
            }
        }
        segs
    };

    for (i, (needle, tpl)) in rules.iter().enumerate() {
        let segs = parse_template(tpl, &mut add_lit);
        let pat = u64::from_le_bytes(**needle);
        let mut build_body = String::from("(local.set $cur (i32.const 16384))\n");
        for seg in segs {
            match seg {
                Seg::Lit(off, len) if len > 0 => {
                    build_body.push_str(&format!(
                        "local.get $cur i32.const {off} i32.const {len} memory.copy\n\
                         local.get $cur i32.const {len} i32.add local.set $cur\n"
                    ));
                }
                Seg::Lit(_, _) => {}
                Seg::EchoReq => {
                    build_body.push_str(
                        "local.get $req_pos i32.const 0 i32.ge_s if\n\
                         local.get $ptr local.get $req_pos i32.add local.get $cur call $copy_q\n\
                         local.get $cur i32.add local.set $cur end\n",
                    );
                }
                Seg::SaveReq => {
                    build_body.push_str(
                        "local.get $req_pos i32.const 0 i32.ge_s if\n\
                         local.get $ptr local.get $req_pos i32.add i32.const 60128 call $copy_q\n\
                         global.set $saved_req_len end\n",
                    );
                }
                Seg::SavedReq => {
                    build_body.push_str(
                        "local.get $cur i32.const 60128 global.get $saved_req_len memory.copy\n\
                         local.get $cur global.get $saved_req_len i32.add local.set $cur\n",
                    );
                }
                Seg::Grant => {
                    build_body.push_str(
                        "local.get $cur i32.const 60000 global.get $grant_len memory.copy\n\
                         local.get $cur global.get $grant_len i32.add local.set $cur\n",
                    );
                }
            }
        }
        let mut guard = String::new();
        if rules[i + 1..].iter().any(|(next, _)| next == needle) {
            flags.push_str(&format!("(global $used{i} (mut i32) (i32.const 0))\n"));
            guard = format!("global.get $used{i} i32.eqz i32.and");
            build_body.push_str(&format!("i32.const 1 global.set $used{i}\n"));
        }
        match_arms.push_str(&format!(
            r#"
            local.get $ptr local.get $len i64.const {pat} call $has8 i32.const 0 i32.ge_s {guard}
            if
                {build_body}
                i64.const 16384 i64.const 32 i64.shl
                local.get $cur i32.const 16384 i32.sub i64.extend_i32_u i64.or return
            end
            "#
        ));
    }

    let (ack_off, ack_len) = add_lit(
        r#"{"ok":[{"command":"open_modal","modal":{"id":"origin_ack","title":"ack","widgets":[]}}]}"#,
    );
    let ack_ptr_len = (u64::from(ack_off) << 32) | u64::from(ack_len);
    let (fb_off, fb_len) = add_lit(fallback_json);
    let fb_ptr_len = (u64::from(fb_off) << 32) | u64::from(fb_len);
    let pat_grant = u64::from_le_bytes(*b"grant\":\"");
    let pat_req = u64::from_le_bytes(*b"st_id\":\"");

    format!(
        r#"(module
            (memory (export "memory") 4 8)
            (global $grant_len (mut i32) (i32.const 0))
            (global $saved_req_len (mut i32) (i32.const 0))
            {flags}
            {data_defs}
            (func (export "iris_abi_version") (result i32) i32.const 2)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 49152)
            (func (export "iris_dealloc") (param i32 i32))
            (func $has8 (param $ptr i32) (param $len i32) (param $pat i64) (result i32)
                (local $i i32)
                (block $out (loop $lp
                    local.get $i i32.const 8 i32.add local.get $len i32.gt_u br_if $out
                    local.get $ptr local.get $i i32.add i64.load align=1 local.get $pat i64.eq
                    if local.get $i i32.const 8 i32.add return end
                    local.get $i i32.const 1 i32.add local.set $i br $lp))
                i32.const -1)
            (func $copy_q (param $src i32) (param $dst i32) (result i32)
                (local $n i32) (local $ch i32)
                (block $done (loop $lp
                    local.get $src local.get $n i32.add i32.load8_u local.set $ch
                    local.get $ch i32.const 34 i32.eq br_if $done
                    local.get $dst local.get $n i32.add local.get $ch i32.store8
                    local.get $n i32.const 1 i32.add local.set $n br $lp))
                local.get $n)
            (func (export "iris_on_event") (param $ptr i32) (param $len i32) (result i64)
                (local $gpos i32) (local $req_pos i32) (local $cur i32)
                local.get $ptr local.get $len i64.const {pat_grant} call $has8 local.set $gpos
                local.get $gpos i32.const 0 i32.ge_s
                if
                    local.get $ptr local.get $gpos i32.add i32.const 60000 call $copy_q
                    global.set $grant_len
                    i64.const {ack_ptr_len}
                    return
                end
                local.get $ptr local.get $len i64.const {pat_req} call $has8 local.set $req_pos
                {match_arms}
                i64.const {fb_ptr_len})
        )"#
    )
}

pub(super) fn package_zip(
    id: &str,
    perms: &[Capability],
    commands: &[CommandSpec],
    url_patterns: &[&str],
    theme: Option<UiThemeSpec>,
    wat_src: &str,
) -> Vec<u8> {
    package_zip_with_sources(id, perms, commands, url_patterns, &[], theme, wat_src)
}

pub(super) fn package_zip_with_sources(
    id: &str,
    perms: &[Capability],
    commands: &[CommandSpec],
    url_patterns: &[&str],
    sources: &[iris_api::v2::source::SourceDescriptor],
    theme: Option<UiThemeSpec>,
    wat_src: &str,
) -> Vec<u8> {
    let mut manifest = serde_json::json!({
        "id": id,
        "name": format!("Plugin {id}"),
        "version": "0.1.0",
        "protocol": 2,
        "abi": 2,
        "api_version": iris_api::PLUGIN_API_VERSION,
        "entry": "plugin.wasm",
        "permissions": perms,
        "commands": commands,
        "url_patterns": url_patterns,
        "sources": sources,
    });
    if let Some(t) = theme {
        manifest["theme"] = serde_json::to_value(t).unwrap();
    }
    wasm_zip(manifest, wat_src)
}

pub(super) fn wasm_zip(manifest: serde_json::Value, wat_src: &str) -> Vec<u8> {
    let wasm = wat::parse_str(wat_src).expect("valid WAT");
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("plugin.json", opts).unwrap();
    zip.write_all(&serde_json::to_vec(&manifest).unwrap())
        .unwrap();
    zip.start_file("plugin.wasm", opts).unwrap();
    zip.write_all(&wasm).unwrap();
    zip.finish().unwrap().into_inner()
}

pub(super) struct LoopbackMediaServer {
    pub(super) url: String,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl LoopbackMediaServer {
    pub(super) fn start(body: Vec<u8>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let worker = thread::spawn(move || {
            while !stop_flag.load(Ordering::Acquire) {
                if let Ok((mut sock, _)) = listener.accept() {
                    let _ = sock.set_nonblocking(false);
                    let _ = sock.set_read_timeout(Some(Duration::from_secs(1)));
                    let mut buf = [0u8; 1024];
                    let _ = sock.read(&mut buf);
                    let _ = write!(
                        sock,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(&body);
                } else {
                    thread::sleep(Duration::from_millis(2));
                }
            }
        });
        Self {
            url,
            stop,
            worker: Some(worker),
        }
    }
}

impl Drop for LoopbackMediaServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.url.trim_start_matches("http://"));
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}
