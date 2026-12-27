use std::time::Instant;

use crate::plugins::{
    ActiveSource, PluginBatchOutcome, PluginContext, PluginController, PluginSideEffect,
};
use crate::test_support::{FakePlayer, TempDir, wait_until};
use futures::channel::mpsc::UnboundedReceiver;
use iris_core::settings::Settings;
use iris_core::store::Store;
use iris_core::vault::CredentialVault;
use iris_plugin_host::{PluginHost, PluginStatus};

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
