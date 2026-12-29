//! Window-owned GPUI presentation adapters (`PluginUiState`, `GlyphCache`, view
//! timers, remote thumbnail executor tasks, and consent/annotation/overlay views)
//! delegating all plugin state and orchestration to [`iris_app::AppModel`].

pub(in crate::ui) mod annotations;
mod consent;
pub(in crate::ui) mod transfer;
pub(in crate::ui) use consent::{
    ConsentInput, format_digest_chunks, meta_field, render_host_consent,
};
pub(in crate::ui) mod overlay;
pub(in crate::ui) mod sources;
mod thumbnails;
pub(in crate::ui) mod timeline;

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Context, RenderImage, SharedString};
use iris_app::{ThumbnailCache, ViewTimerSlot, run_view_timer};

use super::WindowShell;
use crate::assets::Icon;

/// Maps a plugin-declared `SourceDescriptor::icon` name onto a controlled host [`Icon`].
pub(in crate::ui) fn source_icon_for_name(name: Option<&str>) -> Icon {
    match name.map(str::trim) {
        Some(n) if n.eq_ignore_ascii_case("globe") || n.eq_ignore_ascii_case("server") => {
            Icon::Globe
        }
        Some(n) if n.eq_ignore_ascii_case("folder") || n.eq_ignore_ascii_case("cloud") => {
            Icon::Folder
        }
        Some(n) if n.eq_ignore_ascii_case("link") => Icon::Link,
        Some(n) => Icon::from_name(n).unwrap_or(Icon::Puzzle),
        None => Icon::Puzzle,
    }
}

/// Pure GPUI-handle state (`gpui::Task`, shaped `GlyphCache`, decoded `RenderImage`
/// thumbnail cache, and local marker pagination) retained alongside `PluginController`.
#[derive(Default)]
pub(in crate::ui) struct PluginUiState {
    pub(super) window_hidden: bool,
    disclosures: consent::Disclosures,
    transfer_session: u64,
    transfer: Option<transfer::TransferPrompt>,
    pub(in crate::ui) content: super::plugin_ui::content::State,
    view_timers: BTreeMap<u64, (Rc<ViewTimerSlot>, gpui::Task<()>)>,
    pub(in crate::ui) browse_timeouts: BTreeMap<iris_api::v2::Id, gpui::Task<()>>,
    pub(in crate::ui) resolve_timeout: Option<gpui::Task<()>>,
    pub(in crate::ui) inline_form_timeout: Option<gpui::Task<()>>,
    pub(in crate::ui) overlay_wake: Option<gpui::Task<()>>,
    pub(super) glyphs: overlay::GlyphCache,
    pub(super) thumbnails: ThumbnailCache<Arc<RenderImage>>,
    covers: std::cell::RefCell<thumbnails::CoverFrames>,
    pub(in crate::ui) inline_svgs: super::plugin_ui::InlineSvgCache,
    pub(super) marker_page: usize,
    pub(super) marker_page_gen: u64,
    pub(in crate::ui) expanded_diagnostics: Option<String>,
    pub(in crate::ui) active_slider_drag: Option<super::plugin_ui::ActiveSliderDrag>,
    pub(in crate::ui) section_collapsed: BTreeMap<String, bool>,
}

fn section_key_owner(section_key: &str) -> Option<&str> {
    let (len_str, rest) = section_key.split_once(':')?;
    let pid_len: usize = len_str.parse().ok()?;
    let pid = rest.get(..pid_len)?;
    rest.as_bytes()
        .get(pid_len)
        .is_some_and(|&b| b == b':')
        .then_some(pid)
}

impl PluginUiState {
    pub(super) fn marker_page_for(&self, generation: u64) -> usize {
        if self.marker_page_gen == generation {
            self.marker_page
        } else {
            0
        }
    }

    pub(super) fn set_marker_page(&mut self, generation: u64, page: usize) {
        self.marker_page_gen = generation;
        self.marker_page = page;
    }

    pub(in crate::ui) fn reset_marker_page(&mut self) {
        self.marker_page = 0;
        self.marker_page_gen = 0;
    }

    pub(in crate::ui) fn prune_plugin(&mut self, plugin_id: &str) {
        if self.expanded_diagnostics.as_deref() == Some(plugin_id) {
            self.expanded_diagnostics = None;
        }
        self.section_collapsed
            .retain(|key, _| section_key_owner(key) != Some(plugin_id));
    }

    pub(in crate::ui) fn retain_plugins(&mut self, mut keep: impl FnMut(&str) -> bool) {
        if let Some(pid) = self.expanded_diagnostics.as_deref()
            && !keep(pid)
        {
            self.expanded_diagnostics = None;
        }
        self.section_collapsed
            .retain(|key, _| section_key_owner(key).is_some_and(&mut keep));
    }
}

fn desired_view_timers_for_ui(
    modal_timer: Option<ViewTimerSlot>,
    sidebar_timers: Vec<ViewTimerSlot>,
    visible_provider: Option<&str>,
) -> BTreeMap<u64, ViewTimerSlot> {
    modal_timer
        .into_iter()
        .chain(
            sidebar_timers
                .into_iter()
                .filter(|timer| Some(timer.plugin_id.as_str()) == visible_provider),
        )
        .map(|timer| (timer.session, timer))
        .collect()
}

impl WindowShell {
    pub(in crate::ui) fn is_plugin_diagnostics_open(&self, plugin_id: &str) -> bool {
        self.plugin_ui.expanded_diagnostics.as_deref() == Some(plugin_id)
    }

    pub(in crate::ui) fn toggle_plugin_diagnostics(
        &mut self,
        plugin_id: &str,
        cx: &mut Context<Self>,
    ) {
        if self.plugin_ui.expanded_diagnostics.as_deref() == Some(plugin_id) {
            self.plugin_ui.expanded_diagnostics = None;
        } else {
            self.plugin_ui.expanded_diagnostics = Some(plugin_id.to_owned());
        }
        self.notify_ui(cx);
    }

    /// Rendering and keyboard focus must agree on which sections are expanded.
    pub(in crate::ui) fn plugin_section_toggle(
        &self,
        pid: &str,
        index: usize,
        section: &iris_api::SidebarSection,
    ) -> Option<(String, bool)> {
        section.collapsible.then(|| {
            let key = format!("{}:{pid}:{index}:{}", pid.len(), section.heading);
            let collapsed = self.is_plugin_section_collapsed(&key, section.collapsed);
            (key, collapsed)
        })
    }

    fn is_plugin_section_collapsed(&self, section_key: &str, default_collapsed: bool) -> bool {
        self.plugin_ui
            .section_collapsed
            .get(section_key)
            .copied()
            .unwrap_or(default_collapsed)
    }

    pub(in crate::ui) fn toggle_plugin_section_collapsed(
        &mut self,
        section_key: String,
        default_collapsed: bool,
        cx: &mut Context<Self>,
    ) {
        let next = !self.is_plugin_section_collapsed(&section_key, default_collapsed);
        if !self.plugin_ui.section_collapsed.contains_key(&section_key)
            && self.plugin_ui.section_collapsed.len() >= 256
        {
            let _ = self.plugin_ui.section_collapsed.pop_first();
        }
        self.plugin_ui.section_collapsed.insert(section_key, next);
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn plugin_source_icon(&self, plugin_id: &str, source_id: &str) -> Icon {
        source_icon_for_name(
            self.plugins()
                .source_icon_name(plugin_id, source_id)
                .as_deref(),
        )
    }

    pub(in crate::ui) fn plugin_source_badge(
        &self,
        plugin_id: &str,
        source_id: &str,
    ) -> SharedString {
        self.plugins().source_badge(plugin_id, source_id).into()
    }

    pub(super) fn close_plugin_browse(&mut self) {
        let out = self.app.close_plugin_browse();
        self.plugin_ui
            .browse_timeouts
            .retain(|id, _| self.app.plugins().is_browse_pending(*id));
        if out
            .effects
            .contains(&iris_app::PluginSideEffect::ResetSourceThumbnails)
        {
            self.plugin_ui.thumbnails.reset_source_entries();
        }
    }

    pub(super) fn advance_plugin_media(&mut self, cx: &mut Context<Self>) -> bool {
        self.plugin_ui.reset_marker_page();
        let (ok, out) = self.app.advance_plugin_media();
        self.apply_plugin_outcome(out, None, cx);
        ok
    }

    pub(super) fn advance_plugin_seek(&mut self, cx: &mut Context<Self>) {
        let out = self.app.advance_plugin_seek(Instant::now());
        self.apply_plugin_outcome(out, None, cx);
    }

    pub(super) fn announce_plugin_media_if_loaded(&mut self, cx: &mut Context<Self>) {
        let out = self.app.announce_plugin_media_if_loaded(Instant::now());
        self.apply_plugin_outcome(out, None, cx);
    }

    /// Both surfaces render a single provider. A home page or an open
    /// provider picker is visible but has no plugin refresh timer.
    pub(in crate::ui) fn displayed_panel_provider(&self) -> Option<String> {
        if self.plugin_ui.window_hidden {
            return None;
        }
        self.visible_plugin_panel()
            .or_else(|| self.workbench_content_provider().map(str::to_owned))
    }

    fn desired_view_timers(&self) -> BTreeMap<u64, ViewTimerSlot> {
        if self.plugin_ui.transfer.is_some() {
            return BTreeMap::new();
        }
        let visible_provider = self.displayed_panel_provider();
        let modal_timer = self.plugins().active_modal_timer();
        let sidebar_timers = if visible_provider.is_some() {
            self.plugins().sidebar_panel_timers()
        } else {
            Vec::new()
        };
        desired_view_timers_for_ui(modal_timer, sidebar_timers, visible_provider.as_deref())
    }

    pub(super) fn sync_view_timer(&mut self, cx: &mut Context<Self>) {
        let desired = self.desired_view_timers();
        self.plugin_ui
            .view_timers
            .retain(|slot, (timer, _)| desired.get(slot) == Some(timer.as_ref()));
        for (slot, timer) in desired {
            if self.plugin_ui.view_timers.contains_key(&slot) {
                continue;
            }
            let interval = Duration::from_millis(u64::from(timer.interval_ms));
            let timer = Rc::new(timer);
            let expected = Rc::clone(&timer);
            let task = cx.spawn(async move |this, cx| {
                let executor = cx.background_executor().clone();
                run_view_timer(
                    || executor.timer(interval),
                    || {
                        this.update(cx, |this, cx| {
                            // A queued callback cannot fire or remove a replacement task,
                            // even when the new controller declares the same action and period.
                            if this
                                .plugin_ui
                                .view_timers
                                .get(&slot)
                                .is_none_or(|(active, _)| !Rc::ptr_eq(active, &expected))
                            {
                                return false;
                            }
                            if this.desired_view_timers().get(&slot) != Some(expected.as_ref()) {
                                this.plugin_ui.view_timers.remove(&slot);
                                return false;
                            }
                            let out = this.app.fire_view_timer_tick(
                                &expected.plugin_id,
                                &expected.action_id,
                                Instant::now(),
                            );
                            this.apply_plugin_outcome(out, None, cx);
                            true
                        })
                        .unwrap_or(false)
                    },
                )
                .await;
            });
            self.plugin_ui.view_timers.insert(slot, (timer, task));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PluginUiState, desired_view_timers_for_ui, section_key_owner};
    use iris_app::ViewTimerSlot;

    fn timer(session: u64, plugin: &str, action: &str, interval_ms: u32) -> ViewTimerSlot {
        ViewTimerSlot {
            session,
            plugin_id: plugin.into(),
            action_id: action.into(),
            interval_ms,
        }
    }

    #[test]
    fn only_the_displayed_provider_runs_a_panel_timer() {
        let modal = timer(1, "plugin.a", "poll_qr", 250);
        let panel = timer(3, "plugin.b", "tick_b", 250);
        let panels = vec![timer(2, "plugin.a", "tick_a", 2_000), panel.clone()];
        let hidden = desired_view_timers_for_ui(Some(modal.clone()), panels.clone(), None);
        assert_eq!(hidden.len(), 1);
        assert_eq!(hidden.get(&1), Some(&modal));
        let visible = desired_view_timers_for_ui(Some(modal), panels, Some("plugin.b"));
        assert_eq!(visible.len(), 2);
        assert!(!visible.contains_key(&2));
        assert_eq!(visible.get(&3), Some(&panel));
    }

    #[test]
    fn stale_timer_callback_cannot_claim_a_replaced_slot() {
        let old = timer(1, "plugin.a", "tick-old", 250);
        let changed = timer(1, "plugin.a", "tick-new", 500);
        let replacement = timer(2, "plugin.a", "tick-old", 250);
        let accepts = |expected: &ViewTimerSlot, active| {
            desired_view_timers_for_ui(active, vec![], None).get(&expected.session)
                == Some(expected)
        };
        assert!(accepts(&old, Some(old.clone())));
        assert!(!accepts(&old, Some(changed)));
        assert!(!accepts(&old, Some(replacement.clone())));
        assert!(accepts(&replacement, Some(replacement.clone())));
        assert!(!accepts(&old, None));
    }

    #[test]
    fn marker_page_resets_automatically_across_media_generations_and_prunes_plugin_ui_state() {
        let mut ui = PluginUiState::default();
        assert_eq!(ui.marker_page_for(1), 0);
        ui.set_marker_page(1, 3);
        assert_eq!(ui.marker_page_for(1), 3);
        // Switching to a new media generation yields page 0 without leaking page 3.
        assert_eq!(ui.marker_page_for(2), 0);
        ui.reset_marker_page();
        assert_eq!(ui.marker_page_for(1), 0);

        assert_eq!(
            section_key_owner("11:iris.guides:0:General"),
            Some("iris.guides")
        );
        assert_eq!(section_key_owner("7:foo:bar:1:Misc"), Some("foo:bar"));
        assert_eq!(section_key_owner("99:short:0:Misc"), None);

        ui.expanded_diagnostics = Some("iris.guides".into());
        ui.section_collapsed
            .insert("11:iris.guides:0:General".into(), true);
        ui.section_collapsed
            .insert("11:iris.webdav:0:Servers".into(), false);
        ui.prune_plugin("iris.guides");
        assert!(ui.expanded_diagnostics.is_none());
        assert!(
            !ui.section_collapsed
                .contains_key("11:iris.guides:0:General")
        );
        assert!(
            ui.section_collapsed
                .contains_key("11:iris.webdav:0:Servers")
        );

        ui.expanded_diagnostics = Some("iris.webdav".into());
        ui.retain_plugins(|pid| pid == "other.plugin");
        assert!(ui.expanded_diagnostics.is_none());
        assert!(ui.section_collapsed.is_empty());
    }
}
