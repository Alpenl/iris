use super::{Control, StandbyGate};
use crate::{
    actor::Status,
    instance::DetachedBlob,
    scope::GenerationExt,
    stream::prepare::{GuestFactory, Playback, Preparation},
};
use iris_api::v2::{Capability, ErrorCode, Generation, Id, stream::StreamSpec};
use iris_base::net::http_client::HttpCancel;
use std::{collections::BTreeMap, sync::Arc};

pub(crate) struct PlaybackPermit {
    preparation: Preparation,
    preparing_media: HttpCancel,
    relay_media: HttpCancel,
    standby_gate: Arc<StandbyGate>,
}
impl Control {
    /// Host source-request validation precedes this admission. Only this
    /// installation's grant/module can be used for the returned playback.
    pub(crate) fn playback_permit(
        &self,
        window: Id,
        generation: Generation,
        next_media: bool,
    ) -> Result<PlaybackPermit, ErrorCode> {
        self.live()?;
        if let Some(actor) = &self.actor {
            match actor.status() {
                Status::Failed(error) => return Err(error),
                Status::Stopping | Status::Stopped => return Err(ErrorCode::Cancelled),
                _ => {}
            }
        }
        if !self.installed.grants.contains(&Capability::MediaSource)
            && !self.installed.grants.contains(&Capability::UrlResolver)
        {
            return Err(ErrorCode::Denied);
        }
        let state = self.windows.get(&window).ok_or(ErrorCode::StaleHandle)?;
        if state.generation != generation {
            return Err(ErrorCode::StaleHandle);
        }
        let guest = self.module.as_ref().map(|module| GuestFactory {
            engine: self.setup.resources.engine.clone(),
            module: module.clone(),
            capabilities: self.installed.grants.clone(),
            io: self.setup.resources.io.clone(),
            wake: self.setup.wake.clone(),
        });
        let (generation, relay_media) = if next_media {
            (
                generation.next_media()?,
                state.next_media.get_or_init(HttpCancel::default),
            )
        } else {
            (generation, &state.media)
        };
        Ok(PlaybackPermit {
            preparation: Preparation {
                network: self
                    .services
                    .window_network_context(Some(window), state.generation)?
                    .grant()
                    .clone(),
                ledger: self.setup.resources.ledger.clone(),
                generation,
                guest,
                io: Some(self.setup.resources.io.clone()),
            },
            preparing_media: state.media.clone(),
            relay_media: relay_media.clone(),
            standby_gate: self.standby_gate.clone(),
        })
    }
}
impl PlaybackPermit {
    pub(crate) fn predecode(
        self,
        pool: &crate::pool::WorkPool,
        update: Arc<crate::actor::Update>,
        preload_id: Id,
        gesture: iris_api::v2::ViewportGesture,
        source: Option<Box<iris_api::v2::stream::StreamSource>>,
    ) -> Result<(), ErrorCode> {
        let cache = self
            .preparation
            .network
            .videos()
            .ok_or(ErrorCode::StaleHandle)?;
        let entry = cache.claim(preload_id, update.generation, gesture)?;
        let owner = self.preparation.network.owner().to_owned();
        pool.submit(
            &owner,
            Box::new(move || {
                let Ok(_admission) = self.standby_gate.try_begin_admission() else {
                    return;
                };
                if update.is_cancelled() || self.preparing_media.is_cancelled() {
                    return;
                }
                if let Err(code) =
                    self.preparation
                        .decode_frame(entry, source.as_deref(), &update.blobs)
                {
                    log::debug!("video frame skipped code={code:?}");
                }
            }),
        )
    }

    /// Background worker only. Task cancellation ends with preparation; the
    /// ready relay remains bound to installation/window/media lifetime.
    pub(crate) fn prepare(
        self,
        spec: &StreamSpec,
        blobs: &BTreeMap<Id, DetachedBlob>,
        cancel: &HttpCancel,
    ) -> Result<Playback, ErrorCode> {
        let _admission = self.standby_gate.try_begin_admission()?;
        let preparing = self
            .preparing_media
            .child()
            .map_err(|_| ErrorCode::Cancelled)?;
        cancel.link(&preparing).map_err(|_| ErrorCode::Cancelled)?;
        let playback = self.preparation.prepare(spec, blobs, &preparing)?;
        self.relay_media
            .link(playback.relay.session().cancellation())
            .map_err(|_| ErrorCode::Cancelled)?;
        if preparing.is_cancelled() {
            playback.relay.stop();
            return Err(ErrorCode::Cancelled);
        }
        Ok(playback)
    }
}
