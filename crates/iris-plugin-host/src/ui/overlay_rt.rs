//! Timed-overlay clock/window/frame coordination, enhancement lifetime reconciliation,
//! and bounded remote thumbnail workers for [`super::WindowSession`].
use super::{
    PollReport, WindowSession,
    effects::{
        OverlayStep, REMOTE_THUMB_LEASE_BYTES, REMOTE_THUMB_SCRATCH_BYTES, RetainedThumbnail,
        RevokedEnhancements,
    },
};
use crate::{
    hub::Binding,
    ledger::Resource,
    overlay::OverlayBank,
    runtime::{BackgroundResult, WindowAccess},
    stream::remote::RemoteFactory,
};
use futures::channel::oneshot;
use iris_api::v2::{
    Capability, ErrorCode, Generation, HostEvent, Id, enhance::OverlayWindow,
    stream::RemoteResource,
};
use iris_base::net::http_client::HttpCancel;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Completion channel for [`WindowSession::spawn_thumbnail_fetch`].
pub type ThumbnailReceiver<T> =
    oneshot::Receiver<Result<BackgroundResult<RetainedThumbnail<T>>, ErrorCode>>;

impl WindowSession {
    pub(super) fn ensure_overlay_bank(
        &mut self,
        access: &WindowAccess,
        position_ms: u64,
    ) -> Arc<Mutex<OverlayBank>> {
        let overlay_gen = self.overlay_generation();
        self.enhance
            .bank
            .get_or_insert_with(|| {
                Arc::new(Mutex::new(OverlayBank::new(
                    access.resources.ledger.clone(),
                    overlay_gen.media,
                    overlay_gen,
                    position_ms,
                )))
            })
            .clone()
    }

    pub fn reset_timed_overlays(&mut self) {
        self.enhance.reset_overlays();
        self.sync_retained_dependencies();
    }

    pub fn update_overlay_clock(
        &mut self,
        position_secs: f64,
        speed: f64,
        paused: bool,
        buffering: bool,
        duration: f64,
        now: Instant,
    ) {
        self.enhance
            .clock
            .update(position_secs, speed, paused, buffering, duration, now);
    }

    fn drain_pending_overlay_revocations(&mut self) -> bool {
        if self.enhance.pending_overlay_revocations.is_empty() {
            return true;
        }
        let Some(bank) = &self.enhance.bank else {
            self.enhance.pending_overlay_revocations.clear();
            return true;
        };
        let Ok(mut guard) = bank.try_lock() else {
            return false;
        };
        for owner in std::mem::take(&mut self.enhance.pending_overlay_revocations) {
            guard.revoke(&owner);
        }
        true
    }

    /// Reconciles dead enhancement `Binding`s and initializes `OverlayBank` for ready
    /// `UiOverlay` plugins.
    pub fn reconcile_enhancements(
        &mut self,
        media_loaded: bool,
        position_ms: u64,
        now: Instant,
    ) -> (RevokedEnhancements, Vec<PollReport>) {
        self.drain_pending_overlay_revocations();
        let dead: Vec<_> = self
            .enhance
            .bindings
            .iter()
            .filter(|(_, binding)| !binding.is_live())
            .map(|(id, _)| id.clone())
            .collect();
        let mut out = RevokedEnhancements::default();
        for owner in dead {
            self.enhance.text.tracks.retain(|t| t.owner != owner);
            self.enhance.selections.remove(&owner);
            self.enhance.announced.remove(&owner);
            if self
                .enhance
                .timeline
                .as_ref()
                .is_some_and(|lease| lease.owner() == owner)
            {
                self.enhance.timeline = None;
                out.clear_timeline = true;
            }
            if self.enhance.lut_owner.as_deref() == Some(&owner) {
                self.enhance.lut_owner = None;
                out.clear_lut = true;
            }
            self.enhance.remove_pending_for_owner(&owner);
            if let Some(bank) = &self.enhance.bank {
                if let Ok(mut guard) = bank.try_lock() {
                    guard.revoke(&owner);
                } else {
                    self.enhance
                        .pending_overlay_revocations
                        .insert(owner.clone());
                }
            }
            self.enhance.bindings.remove(&owner);
            out.revoked_owners.push(owner);
        }
        let overlays: Vec<_> = self
            .list()
            .iter()
            .filter_map(|p| {
                p.binding
                    .as_ref()
                    .filter(|b| {
                        b.is_live()
                            && b.installed.grants.contains(&Capability::UiOverlay)
                            && self.client.is_ready(&p.id)
                    })
                    .cloned()
            })
            .collect();
        for binding in overlays {
            let owner = binding.installed.installation_id.clone();
            if self.enhance.pending_overlay_revocations.contains(&owner)
                && !self.drain_pending_overlay_revocations()
            {
                continue;
            }
            let Ok(access) = self.client.access(&binding.installed.plugin_id) else {
                continue;
            };
            self.ensure_overlay_bank(&access, position_ms);
            self.enhance.bindings.insert(owner, binding);
        }
        let reports = self.update_overlay_window(media_loaded, now);
        self.sync_retained_dependencies();
        (out, reports)
    }

    pub fn update_overlay_window(&mut self, media_loaded: bool, now: Instant) -> Vec<PollReport> {
        if !media_loaded {
            return Vec::new();
        }
        let Some(bank) = self.enhance.bank.as_ref() else {
            return Vec::new();
        };
        let position = self.enhance.clock.position_ms(now);
        let overlay_gen = self.overlay_generation();
        let (changed, window) = {
            let Ok(mut guard) = bank.try_lock() else {
                return Vec::new();
            };
            for owner in std::mem::take(&mut self.enhance.pending_overlay_revocations) {
                guard.revoke(&owner);
            }
            let changed = guard
                .advance(self.generation().media, overlay_gen, position)
                .unwrap_or(false);
            (changed, guard.window().clone())
        };
        self.collect_overlay_window_reports(changed, window)
    }

    pub fn step_overlay_frame(&mut self, media_loaded: bool, now: Instant) -> OverlayStep {
        if !media_loaded {
            return OverlayStep::Empty;
        }
        let Some(bank) = self.enhance.bank.clone() else {
            return OverlayStep::Empty;
        };
        let clock = &self.enhance.clock;
        let (position, paused, speed) = (
            clock.position_ms(now),
            clock.effectively_paused(now),
            clock.speed(),
        );
        let generation = self.overlay_generation();
        let has_unannounced = self.enhance.bindings.values().any(|b| {
            b.is_live()
                && b.installed.grants.contains(&Capability::UiOverlay)
                && self.enhance.announced.get(&b.installed.installation_id) != Some(&generation)
        });
        let (frame, window_changed) = {
            let Ok(mut guard) = bank.try_lock() else {
                return OverlayStep::Busy {
                    retry_after: (!paused).then_some(Duration::from_millis(16)),
                };
            };
            for owner in std::mem::take(&mut self.enhance.pending_overlay_revocations) {
                guard.revoke(&owner);
            }
            let changed = guard
                .advance(self.generation().media, generation, position)
                .unwrap_or(false);
            let window_changed =
                (changed || has_unannounced).then(|| (changed, guard.window().clone()));
            let frame = (!guard.is_empty()).then(|| guard.frame(position, paused, speed));
            (frame, window_changed)
        };
        let reports = window_changed
            .map(|(changed, next_window)| self.collect_overlay_window_reports(changed, next_window))
            .unwrap_or_default();
        let Some(Ok(mut frame)) = frame else {
            return OverlayStep::Updated {
                frame: None,
                reports,
            };
        };
        frame.cues.retain(|cue| {
            !self
                .enhance
                .pending_overlay_revocations
                .contains(cue.owner.as_str())
                && self
                    .enhance
                    .bindings
                    .get(cue.owner.as_str())
                    .is_some_and(|b| b.is_live())
        });
        OverlayStep::Updated {
            frame: Some(Arc::new(frame)),
            reports,
        }
    }

    fn collect_overlay_window_reports(
        &mut self,
        changed: bool,
        window: OverlayWindow,
    ) -> Vec<PollReport> {
        let generation = self.overlay_generation();
        let media = self.generation().media;
        let recipients: Vec<_> = self
            .enhance
            .bindings
            .values()
            .filter(|b| {
                b.is_live()
                    && b.installed.grants.contains(&Capability::UiOverlay)
                    && (changed
                        || self.enhance.announced.get(&b.installed.installation_id)
                            != Some(&generation))
            })
            .map(|b| {
                (
                    b.installed.plugin_id.clone(),
                    b.installed.installation_id.clone(),
                )
            })
            .collect();
        let mut reports = Vec::new();
        for (plugin, owner) in recipients {
            let report = self.send_to(
                &plugin,
                HostEvent::OverlayWindowChanged {
                    media,
                    generation,
                    window: window.clone(),
                },
            );
            if report.notices.is_empty() {
                self.enhance.announced.insert(owner, generation);
            }
            reports.push(report);
        }
        reports
    }

    /// A cached cover remains displayable only in the granting window with
    /// live capabilities. Reconfirming a private origin retires its previous ID.
    pub fn cover_window(&self, binding: &Arc<Binding>, resource: &RemoteResource) -> Option<Id> {
        self.source_thumbnail_access(&binding.installed.plugin_id, binding, resource)?;
        Some(self.client.window_id())
    }

    fn source_thumbnail_access(
        &self,
        plugin_id: &str,
        binding: &Arc<Binding>,
        resource: &RemoteResource,
    ) -> Option<WindowAccess> {
        if !binding.is_live()
            || !self
                .binding(plugin_id)
                .is_some_and(|cur| Arc::ptr_eq(cur, binding))
            || !self.client.is_ready(plugin_id)
        {
            return None;
        }
        let access = self.client.access(plugin_id).ok()?;
        access
            .check(access.generation, Capability::MediaSource)
            .ok()?;
        access.check(access.generation, Capability::NetHttp).ok()?;
        access.network.check_live().ok()?;
        if let Some(grant) = resource.origin_grant {
            access.network.confirmed_origin(grant).ok()?;
        }
        Some(access)
    }

    /// Schedules a bounded background remote thumbnail fetch + decode with `Ledger`
    /// scratch and cache reservations. Returns `Ok(None)` when the plugin is not
    /// currently attached/eligible without triggering quota cooldowns.
    pub fn spawn_thumbnail_fetch<T: Send + 'static>(
        &self,
        plugin_id: &str,
        binding: Arc<Binding>,
        resource: RemoteResource,
        parent_cancel: &HttpCancel,
        decode: impl FnOnce(&[u8], &mut dyn FnMut(u64) -> bool) -> Option<T> + Send + 'static,
    ) -> Result<Option<(Generation, ThumbnailReceiver<T>)>, ErrorCode> {
        crate::validation::remote(&resource)?;
        let Some(access) = self.source_thumbnail_access(plugin_id, &binding, &resource) else {
            return Ok(None);
        };
        Self::spawn_thumbnail_worker(access, binding, resource, parent_cancel, decode)
    }

    /// Schedules a bounded background remote thumbnail fetch for a `Widget::ListItem`
    /// inside a plugin sidebar panel or modal. Enforces a live `Binding`, `Capability::NetHttp`,
    /// and (`Capability::UiSidebar` or `Capability::UiModal`), reusing the same `RemoteFactory`
    /// network grant and `Ledger` reservations as `SourcePage` thumbnails.
    pub fn spawn_widget_thumbnail_fetch<T: Send + 'static>(
        &self,
        plugin_id: &str,
        binding: Arc<Binding>,
        resource: RemoteResource,
        parent_cancel: &HttpCancel,
        decode: impl FnOnce(&[u8], &mut dyn FnMut(u64) -> bool) -> Option<T> + Send + 'static,
    ) -> Result<Option<(Generation, ThumbnailReceiver<T>)>, ErrorCode> {
        crate::validation::remote(&resource)?;
        if !binding.is_live()
            || !self
                .binding(plugin_id)
                .is_some_and(|cur| Arc::ptr_eq(cur, &binding))
            || !self.client.is_ready(plugin_id)
        {
            return Ok(None);
        }
        let Ok(access) = self.client.access(plugin_id) else {
            return Ok(None);
        };
        if !widget_thumbnail_authorized(&access.capabilities)
            || access
                .check(access.generation, Capability::NetHttp)
                .is_err()
        {
            return Ok(None);
        }
        Self::spawn_thumbnail_worker(access, binding, resource, parent_cancel, decode)
    }

    fn spawn_thumbnail_worker<T: Send + 'static>(
        access: WindowAccess,
        binding: Arc<Binding>,
        resource: RemoteResource,
        parent_cancel: &HttpCancel,
        decode: impl FnOnce(&[u8], &mut dyn FnMut(u64) -> bool) -> Option<T> + Send + 'static,
    ) -> Result<Option<(Generation, ThumbnailReceiver<T>)>, ErrorCode> {
        let generation = access.generation;
        let Ok(cancel) = access.request_cancel(parent_cancel) else {
            return Ok(None);
        };
        let rx = access.background(move |access| {
            if !binding.is_live() {
                return Err(ErrorCode::Cancelled);
            }
            let mut scratch = access.resources.ledger.reserve(
                &access.owner,
                &[(Resource::HostBytes, REMOTE_THUMB_SCRATCH_BYTES)],
            )?;
            let lease = access.resources.ledger.reserve(
                &access.owner,
                &[(Resource::HostBytes, REMOTE_THUMB_LEASE_BYTES)],
            )?;
            let fetched =
                RemoteFactory::new(access.network.clone(), access.resources.ledger.clone())?
                    .fetch_thumbnail(&resource, &cancel);
            // Charge only the actual image dimensions in addition to the
            // compressed download buffer. Release both after downsampling.
            let mut failure = None;
            let image = fetched.ok().and_then(|data| {
                if cancel.is_cancelled() || !binding.is_live() {
                    return None;
                }
                decode(data.bytes(), &mut |bytes| match scratch
                    .extend(&[(Resource::HostBytes, bytes)])
                {
                    Ok(()) => true,
                    Err(code) => {
                        failure = Some(code);
                        false
                    }
                })
            });
            if let Some(code) = failure {
                return Err(code);
            }
            drop(scratch);
            let retained = RetainedThumbnail::new(image, lease);
            if cancel.is_cancelled() || !binding.is_live() {
                return Err(ErrorCode::Cancelled);
            }
            Ok(retained)
        })?;
        Ok(Some((generation, rx)))
    }
}

fn widget_thumbnail_authorized(grants: &std::collections::BTreeSet<Capability>) -> bool {
    grants.contains(&Capability::NetHttp)
        && (grants.contains(&Capability::UiSidebar) || grants.contains(&Capability::UiModal))
}

#[cfg(test)]
mod tests {
    use super::widget_thumbnail_authorized;
    use iris_api::v2::{Capability, ErrorCode, stream::RemoteResource};
    use std::collections::BTreeSet;

    #[test]
    fn widget_thumbnail_requires_net_http_and_ui_surface_grant() {
        assert!(!widget_thumbnail_authorized(&BTreeSet::new()));
        assert!(!widget_thumbnail_authorized(&BTreeSet::from([
            Capability::UiSidebar,
            Capability::UiModal,
        ])));
        assert!(!widget_thumbnail_authorized(&BTreeSet::from([
            Capability::NetHttp,
            Capability::MediaSource,
        ])));
        assert!(widget_thumbnail_authorized(&BTreeSet::from([
            Capability::NetHttp,
            Capability::UiSidebar,
        ])));
        assert!(widget_thumbnail_authorized(&BTreeSet::from([
            Capability::NetHttp,
            Capability::UiModal,
        ])));
    }

    #[test]
    fn widget_thumbnail_remote_validation_rejects_non_http_and_injected_headers() {
        let bad_scheme = RemoteResource {
            url: "file:///etc/passwd".into(),
            headers: Vec::new(),
            origin_grant: None,
        };
        assert_eq!(
            crate::validation::remote(&bad_scheme),
            Err(ErrorCode::Denied)
        );
        let bad_header = RemoteResource {
            url: "https://cdn.example.com/a.jpg".into(),
            headers: vec![("Cookie".into(), "a=1\r\nX-Evil: 2".into())],
            origin_grant: None,
        };
        assert!(crate::validation::remote(&bad_header).is_err());
        let ok = RemoteResource {
            url: "https://cdn.example.com/a.jpg".into(),
            headers: vec![("Referer".into(), "https://example.com/".into())],
            origin_grant: None,
        };
        assert_eq!(crate::validation::remote(&ok), Ok(()));
    }
}
