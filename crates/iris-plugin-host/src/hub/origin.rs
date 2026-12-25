use super::{
    Binding, Notice,
    jobs::{Work, guarded},
    review_slots::{ReviewPhase, ReviewSlot},
    worker::{Plugin, Worker},
};
use crate::actor::Update;
use crate::network::{
    NetworkGrant,
    consent::{OriginReview, OriginStore, SavedOrigin},
    parse_consent_origin_url,
};
use iris_api::v2::{ErrorCode, Generation, HostEvent, Id, task_result::OriginResult};
use iris_base::net::http_client::HttpCancel;
use std::{net::IpAddr, sync::Arc, time::Duration};

const ORIGIN_REVIEW_TTL: Duration = Duration::from_secs(300);

pub struct OriginSummary {
    pub id: Id,
    pub binding: Arc<Binding>,
    pub generation: Generation,
    pub origin: String,
    pub ips: Vec<IpAddr>,
    pub private: bool,
    pub plaintext: bool,
    pub previous: Option<SavedOrigin>,
}

pub(super) struct OriginReviewMeta {
    pub binding: Arc<Binding>,
    pub generation: Generation,
    pub request: Id,
    pub from_source: bool,
    pub origin: String,
    pub network: NetworkGrant,
    pub store: OriginStore,
    pub cancel: HttpCancel,
}

impl OriginReviewMeta {
    pub(super) fn installation_id(&self) -> &str {
        &self.binding.installed.installation_id
    }
}

impl Worker {
    fn origin_source_cancel(
        &self,
        window: Id,
        binding: &Binding,
        request: Id,
    ) -> Option<HttpCancel> {
        let win = self.active_window(window)?;
        let state = win.inbox.lock();
        let ticket = state
            .requests
            .checked(
                &binding.installed.installation_id,
                request,
                win.generation.context,
            )
            .ok()?;
        Some(ticket.cancel.clone())
    }

    /// A guest can reuse a live browse ID in a separate command. Only its
    /// actual request turn (or a task started by it) carries the ticket's token.
    pub(super) fn origin_from_source(
        &self,
        window: Id,
        binding: &Binding,
        update: &Update,
        request: Id,
    ) -> bool {
        self.origin_source_cancel(window, binding, request)
            .is_some_and(|cancel| update.is_scoped_to(&cancel))
    }

    pub(super) fn reply_origin(
        &self,
        window: Id,
        binding: &Binding,
        request: Id,
        origin: String,
        from_source: bool,
        result: Option<OriginResult>,
    ) -> Result<(), ErrorCode> {
        let Some(control) = self
            .plugins
            .get(&binding.installed.plugin_id)
            .and_then(Plugin::control)
        else {
            return Ok(());
        };
        // Review survives the source request. Host IDs are never reused, so
        // rechecking the live ticket recovers only the original continuation.
        let cancel = if from_source {
            self.origin_source_cancel(window, binding, request)
        } else {
            None
        };
        control.send_with_blob(
            window,
            HostEvent::OriginGranted {
                request_id: request,
                origin,
                grant: result.as_ref().map(|r| r.origin_grant),
                insecure_auth: result.is_some_and(|r| r.insecure_auth),
            },
            cancel,
            false,
            None,
            None,
        )
    }

    pub(crate) fn request_origin(
        &mut self,
        window: Id,
        binding: Arc<Binding>,
        update: &Update,
        request: Id,
        raw: &str,
    ) -> Result<(), ErrorCode> {
        let generation = update.generation;
        if self.origins.is_full()
            || self
                .origins
                .active_values()
                .any(|slot| slot.meta.installation_id() == binding.installed.installation_id)
        {
            return Err(ErrorCode::Backpressure);
        }
        if self
            .active_window(window)
            .is_none_or(|w| w.generation.context != generation.context)
            || !binding.is_live()
        {
            return Err(ErrorCode::StaleHandle);
        }
        let (origin, _) = parse_consent_origin_url(raw)?;
        let origin = origin.display();
        let control = self
            .plugins
            .get(&binding.installed.plugin_id)
            .and_then(Plugin::control)
            .ok_or(ErrorCode::StaleHandle)?;
        let network = control.network().clone();
        let store = control.origins().clone();
        let id = Id(super::super::instance::next_id()?);
        let cancel = HttpCancel::default();
        let (job_network, job_store, job_cancel, job_origin) = (
            network.clone(),
            store.clone(),
            cancel.clone(),
            origin.clone(),
        );
        self.submit(false, "origin-review", move || Work::OriginReviewed {
            id,
            result: guarded(|| job_store.review(&job_network, &job_origin, &job_cancel))
                .map(Box::new),
        })?;
        self.origins.insert_preparing(
            id,
            window,
            ORIGIN_REVIEW_TTL,
            OriginReviewMeta {
                from_source: self.origin_from_source(window, &binding, update, request),
                binding,
                generation,
                request,
                origin,
                network,
                store,
                cancel,
            },
        );
        Ok(())
    }

    pub(crate) fn origin_reviewed(&mut self, id: Id, result: Result<OriginReview, ErrorCode>) {
        let pending_window = self.origins.get(&id).map(|slot| slot.window);
        let active = pending_window
            .and_then(|win_id| self.windows.get(&win_id))
            .map(|w| (w.generation, w.inbox.clone()));
        let Some(slot) = self.origins.finish_preparing(id) else {
            return;
        };
        let result = result.and_then(|review| {
            let (win_gen, inbox) = active.ok_or(ErrorCode::StaleHandle)?;
            if !slot.meta.binding.is_live() || win_gen.context != slot.meta.generation.context {
                return Err(ErrorCode::StaleHandle);
            }
            let summary = Arc::new(OriginSummary {
                id,
                binding: slot.meta.binding.clone(),
                generation: slot.meta.generation,
                origin: review.origin().into(),
                ips: review.ips().to_vec(),
                private: review.private(),
                plaintext: review.plaintext(),
                previous: review.previous().cloned(),
            });
            inbox.push(Notice::Origin(summary))?;
            slot.phase = ReviewPhase::AwaitingConfirm(review);
            Ok(())
        });
        if let Err(error) = result {
            self.origin_applied(id, Err(error));
        }
    }

    pub(crate) fn confirm_origin(
        &mut self,
        window: Id,
        id: Id,
        allow: bool,
        insecure: bool,
    ) -> Result<(), ErrorCode> {
        let slot = self.origins.get(&id).ok_or(ErrorCode::StaleHandle)?;
        if slot.window != window {
            return Err(ErrorCode::Denied);
        }
        if self
            .active_window(window)
            .is_none_or(|w| w.generation.context != slot.meta.generation.context)
            || slot.expires.is_expired()
            || !slot.meta.binding.is_live()
        {
            return Err(ErrorCode::StaleHandle);
        }
        if !matches!(slot.phase, ReviewPhase::AwaitingConfirm(_)) {
            return Err(ErrorCode::Backpressure);
        }
        if !allow {
            self.origin_applied(id, Err(ErrorCode::Denied));
            return Ok(());
        }
        let lease = self.reserve_job_lease()?;
        let (meta, review) = self
            .origins
            .begin_applying(id)
            .ok_or(ErrorCode::Backpressure)?;
        let (network, store, cancel) = (
            meta.network.clone(),
            meta.store.clone(),
            meta.cancel.clone(),
        );
        let result = self.submit_reserved(false, "origin-approve", lease, move || {
            Work::OriginApplied {
                id,
                result: guarded(|| store.approve(&network, review, insecure, &cancel)),
            }
        });
        if let Err(error) = result {
            self.origin_applied(id, Err(error));
        }
        Ok(())
    }

    pub(crate) fn origin_applied(&mut self, id: Id, result: Result<OriginResult, ErrorCode>) {
        let Some(slot) = self.origins.remove(id) else {
            return;
        };
        self.deliver_origin_result(id, slot, result);
    }

    fn deliver_origin_result(
        &mut self,
        id: Id,
        slot: ReviewSlot<OriginReviewMeta, OriginReview>,
        result: Result<OriginResult, ErrorCode>,
    ) {
        let window = slot.window;
        let meta = slot.meta;
        meta.cancel.cancel();
        let Some((win_gen, inbox)) = self
            .active_window(window)
            .map(|w| (w.generation, w.inbox.clone()))
        else {
            return;
        };
        if let Err(err) = inbox.push(Notice::OriginClosed(id)) {
            log::warn!("failed to deliver OriginClosed notice for {id:?}: {err:?}");
        }
        if win_gen.context != meta.generation.context || !meta.binding.is_live() {
            return;
        }
        let plugin = &meta.binding.installed.plugin_id;
        if let Err(error) = &result
            && *error != ErrorCode::Denied
        {
            // An independent review has its own host ID. Its guest ID
            // belongs only to OriginGranted, not to a source or modal.
            let request = if meta.from_source { meta.request } else { id };
            self.error(window, Some(plugin.clone()), Some(request), *error, None);
        }
        if let Err(error) = self.reply_origin(
            window,
            &meta.binding,
            meta.request,
            meta.origin,
            meta.from_source,
            result.ok(),
        ) {
            self.fail_plugin(plugin, error);
        }
    }

    pub(crate) fn expire_origins(&mut self) {
        let windows = &self.windows;
        // `ReviewTable::drain_expired` never expires `ReviewPhase::Applying`, so an
        // in-flight disk approval cannot be aborted after explicit user consent.
        let expired = self.origins.drain_expired(|slot| {
            let window_live = windows
                .get(&slot.window)
                .is_some_and(|w| w.generation.context == slot.meta.generation.context);
            !slot.meta.binding.is_live() || slot.expires.is_expired() || !window_live
        });
        for (id, slot) in expired {
            self.deliver_origin_result(id, slot, Err(ErrorCode::StaleHandle));
        }
    }
}
