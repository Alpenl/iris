//! Bounded PCM reads of the current local file's selected audio track.
use super::FileExecutor;
use crate::{
    actor::{IoOutcome, Operation, TaskContext},
    instance::Blob,
    ledger::{ActivityLease, Resource},
};
use iris_api::v2::{
    ErrorCode, Id,
    task::{MEDIA_AUDIO_MAX_MS, MEDIA_AUDIO_SAMPLE_RATE},
};
use iris_base::net::http_client::HttpCancel;
use iris_core::player::audio_segment;
use std::{path::PathBuf, sync::Arc};

/// Readable audio of the current file. The token outlives seeks, and is cancelled
/// once the file or track changes, or the player stops sharing it.
pub(super) struct AudioSource {
    media: Id,
    path: PathBuf,
    track: i64,
    cancel: HttpCancel,
}

impl AudioSource {
    pub(super) fn cancel(&self) {
        self.cancel.cancel();
    }
}

/// Keeps an unchanged source and its running reads; otherwise returns the replaced
/// one, to be cancelled outside the executor lock.
pub(super) fn replace(
    slot: &mut Option<AudioSource>,
    media: Id,
    path: Option<&PathBuf>,
    track: Option<i64>,
) -> Option<AudioSource> {
    let next = path.zip(track);
    if let (Some(current), Some((path, track))) = (slot.as_ref(), next)
        && current.media == media
        && current.path == *path
        && current.track == track
    {
        return None;
    }
    std::mem::replace(
        slot,
        next.map(|(path, track)| AudioSource {
            media,
            path: path.clone(),
            track,
            cancel: HttpCancel::default(),
        }),
    )
}

impl FileExecutor {
    pub(super) fn read_audio(
        &self,
        media: Id,
        track: i64,
        start_ms: u64,
        duration_ms: u32,
        activity: ActivityLease,
        context: TaskContext,
    ) -> Result<Operation, ErrorCode> {
        if duration_ms == 0 || duration_ms > MEDIA_AUDIO_MAX_MS {
            return Err(ErrorCode::RangeInvalid);
        }
        let (path, source) = {
            let state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
            let source = state.audio.as_ref().ok_or(ErrorCode::BadState)?;
            if source.media != media || source.track != track {
                return Err(ErrorCode::StaleHandle);
            }
            (source.path.clone(), source.cancel.clone())
        };
        let bytes = u64::from(duration_ms) * u64::from(MEDIA_AUDIO_SAMPLE_RATE) * 2 / 1000;
        let lease = self.0.shared.ledger.reserve(
            &context.owner,
            &[
                (Resource::AudioDecode, 1),
                (Resource::HostBytes, bytes + 8192),
                (Resource::TempBytes, bytes + 8192),
            ],
        )?;
        Ok(Operation::blocking(move || {
            let _activity = activity;
            let _lease = lease;
            let cancel = HttpCancel::default();
            source.link(&cancel).map_err(|_| ErrorCode::StaleHandle)?;
            context
                .cancel
                .link(&cancel)
                .map_err(|_| ErrorCode::Cancelled)?;
            let safe_path = crate::files::identity::path_without_links(&path)?;
            let decoded = audio_segment(
                &safe_path,
                track,
                start_ms as f64 / 1000.,
                f64::from(duration_ms) / 1000.,
                &cancel,
            );
            if context.cancel.is_cancelled() {
                return Err(ErrorCode::Cancelled);
            }
            if source.is_cancelled() {
                return Err(ErrorCode::StaleHandle);
            }
            let pcm = decoded.map_err(|error| {
                log::warn!("plugin audio read failed: {error:#}");
                ErrorCode::IoError
            })?;
            // Decoding may round one sample short; only a missing 20 ms is the end.
            let slack = u64::from(MEDIA_AUDIO_SAMPLE_RATE) * 2 / 50;
            let eof = pcm.len() as u64 + slack < bytes;
            let blob = Arc::new(Blob::new(&context.ledger, &context.owner, pcm)?);
            Ok(IoOutcome::new(
                serde_json::json!({ "eof": eof }),
                Some(blob),
            ))
        }))
    }
}
