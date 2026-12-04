//! Narrow `IRIS_CONTROL` diagnostic snapshot and debug-command forwarding APIs
//! on [`super::AppModel`], gated strictly behind `#[cfg(any(debug_assertions, feature = "devtools"))]`.

#[cfg(any(debug_assertions, feature = "devtools"))]
use std::path::PathBuf;

#[cfg(any(debug_assertions, feature = "devtools"))]
use iris_api::v2::{ErrorCode, Id};
#[cfg(any(debug_assertions, feature = "devtools"))]
use iris_core::catalog::MediaFilter;
#[cfg(any(debug_assertions, feature = "devtools"))]
use iris_core::keymap::KeymapScheme;
#[cfg(any(debug_assertions, feature = "devtools"))]
use iris_core::player::{AspectMode, Session};
#[cfg(any(debug_assertions, feature = "devtools"))]
use iris_core::preset::SidebarMode;
#[cfg(any(debug_assertions, feature = "devtools"))]
use iris_core::settings::Side;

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

/// Read-only headless diagnostic snapshot for `[iris/control] ui ...`.
#[cfg(any(debug_assertions, feature = "devtools"))]
#[derive(Clone, Debug, PartialEq)]
pub struct DebugUiSnapshot<'a> {
    pub active_preset: &'a str,
    pub seek_step: f64,
    pub always_on_top: bool,
    pub photo_filmstrip: bool,
    pub sidebar_mode: SidebarMode,
    pub rows_len: usize,
    pub queue_len: usize,
    pub keymap_scheme: KeymapScheme,
    pub theme_id: &'a str,
    pub hide_titlebar: bool,
    pub modal_open: bool,
    pub sources_len: usize,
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

    /// Captures the headless domain fields formatted by `[iris/control] ui`.
    pub fn debug_ui_snapshot(&self) -> DebugUiSnapshot<'_> {
        let s = &self.workbench.settings;
        DebugUiSnapshot {
            active_preset: &s.active_preset,
            seek_step: s.seek_step,
            always_on_top: s.always_on_top,
            photo_filmstrip: s.photo_filmstrip,
            sidebar_mode: self.catalog.sidebar_mode(),
            rows_len: self.catalog.rows().len(),
            queue_len: self.catalog.queue().len(),
            keymap_scheme: self.workbench.keymap.scheme,
            theme_id: &s.theme_id,
            hide_titlebar: self.effective_hide_titlebar(),
            modal_open: self.plugins.active_modal().is_some(),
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
