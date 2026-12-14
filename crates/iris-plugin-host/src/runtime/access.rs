//! Trusted UI capabilities for one installation/window/media. No guest path or
//! authority is promoted through this interface; callers retain Binding checks.
use super::{Control, Resources, StandbyGate};
use crate::{
    enhancement::{Attachment, AttachmentContext, AttachmentRegistry, AttachmentSpec},
    files::FileExecutor,
    ledger::{Reservation, Resource},
    network::NetworkGrant,
};
use futures::channel::oneshot;
use iris_api::v2::{Capability, ErrorCode, Generation, Id, Role};
use iris_base::net::http_client::HttpCancel;
use std::{collections::BTreeSet, sync::Arc};

#[derive(Clone)]
pub(crate) struct WindowAccess {
    pub instance: Id,
    pub generation: Generation,
    pub owner: String,
    pub capabilities: BTreeSet<Capability>,
    pub network: NetworkGrant,
    pub files: FileExecutor,
    pub resources: Resources,
    pub cancel: HttpCancel,
    pub attachments: Arc<AttachmentRegistry>,
    pub(crate) standby_gate: Arc<StandbyGate>,
}
pub struct BackgroundResult<T> {
    pub value: T,
    _lease: Reservation,
}
impl<T> BackgroundResult<T> {
    pub(crate) fn into_parts(self) -> (T, Reservation) {
        (self.value, self._lease)
    }
}
impl WindowAccess {
    pub(crate) fn request_cancel(&self, parent: &HttpCancel) -> Result<HttpCancel, ErrorCode> {
        let child = self.cancel.child().map_err(|_| ErrorCode::Cancelled)?;
        parent.link(&child).map_err(|_| ErrorCode::Cancelled)?;
        Ok(child)
    }
    pub(crate) fn check(
        &self,
        generation: Generation,
        capability: Capability,
    ) -> Result<(), ErrorCode> {
        if self.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        if self.generation != generation {
            return Err(ErrorCode::StaleHandle);
        }
        if !self.capabilities.contains(&capability) {
            return Err(ErrorCode::Denied);
        }
        Ok(())
    }
    /// Bounded shared control-I/O workers. Reservations live through completion
    /// delivery, including if the receiving window has already disappeared.
    pub(crate) fn background<T: Send + 'static>(
        &self,
        work: impl FnOnce(Self) -> Result<T, ErrorCode> + Send + 'static,
    ) -> Result<oneshot::Receiver<Result<BackgroundResult<T>, ErrorCode>>, ErrorCode> {
        let (tx, rx) = oneshot::channel();
        self.background_with(work, move |result| {
            let _ = tx.send(result);
        })?;
        Ok(rx)
    }

    pub(crate) fn background_with<T: Send + 'static>(
        &self,
        work: impl FnOnce(Self) -> Result<T, ErrorCode> + Send + 'static,
        complete: impl FnOnce(Result<BackgroundResult<T>, ErrorCode>) + Send + 'static,
    ) -> Result<(), ErrorCode> {
        let _admission = self.standby_gate.try_begin_admission()?;
        if self.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        let lease = self.resources.ledger.reserve(
            &self.owner,
            &[(Resource::Task, 1), (Resource::HostBytes, 2 << 20)],
        )?;
        let access = self.clone();
        self.resources.io.submit(
            Role::Control,
            &self.owner,
            Box::new(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if access.cancel.is_cancelled() {
                        Err(ErrorCode::Cancelled)
                    } else {
                        work(access)
                    }
                }))
                .unwrap_or(Err(ErrorCode::Internal));
                complete(result.map(|value| BackgroundResult {
                    value,
                    _lease: lease,
                }));
            }),
        )
    }

    /// Validates `generation` against this window capability before preparing a
    /// sealed loopback attachment.
    pub(crate) fn prepare_attachment_for(
        &self,
        generation: Generation,
        spec: AttachmentSpec,
    ) -> Result<Arc<Attachment>, ErrorCode> {
        self.check(generation, Capability::MediaEnhance)?;
        crate::enhancement::prepare_attachment(
            AttachmentContext {
                owner: &self.owner,
                generation,
                network: &self.network,
                files: &self.files,
                ledger: &self.resources.ledger,
                cancel: &self.cancel,
                attachments: &self.attachments,
            },
            spec,
        )
    }

    /// Prepares an independent translated subtitle attachment under
    /// [`Capability::SubtitleTranslate`]. Tolerates ordinary seek advances while
    /// strictly enforcing matching `(media, context)` generation and linking
    /// `grant_cancel` so revocation, track revision bumps, or window/workbench
    /// close immediately cancel attachment preparation.
    pub(crate) fn prepare_translated_subtitle_for(
        &self,
        generation: Generation,
        grant_cancel: &HttpCancel,
        spec: AttachmentSpec,
    ) -> Result<Arc<Attachment>, ErrorCode> {
        let cancel = self.request_cancel(grant_cancel)?;
        if cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        if self.generation.media != generation.media
            || self.generation.context != generation.context
        {
            return Err(ErrorCode::StaleHandle);
        }
        if !self.capabilities.contains(&Capability::SubtitleTranslate) {
            return Err(ErrorCode::Denied);
        }
        crate::enhancement::prepare_attachment(
            AttachmentContext {
                owner: &self.owner,
                generation: self.generation,
                network: &self.network,
                files: &self.files,
                ledger: &self.resources.ledger,
                cancel: &cancel,
                attachments: &self.attachments,
            },
            spec,
        )
    }
}
impl Control {
    pub(crate) fn window_access(&self, window: Id) -> Result<WindowAccess, ErrorCode> {
        self.live()?;
        let state = self.windows.get(&window).ok_or(ErrorCode::StaleHandle)?;
        Ok(WindowAccess {
            instance: self.control_id,
            generation: state.generation,
            owner: self.installed.installation_id.clone(),
            capabilities: self.installed.grants.clone(),
            network: self.network.clone(),
            files: state.files.clone(),
            resources: self.setup.resources.clone(),
            cancel: state.media.clone(),
            attachments: state.attachments.clone(),
            standby_gate: self.standby_gate.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Attachment, AttachmentSpec, ErrorCode, WindowAccess};
    use std::sync::Arc;

    impl WindowAccess {
        pub(crate) fn prepare_attachment(
            &self,
            spec: AttachmentSpec,
        ) -> Result<Arc<Attachment>, ErrorCode> {
            self.prepare_attachment_for(self.generation, spec)
        }
    }
}
