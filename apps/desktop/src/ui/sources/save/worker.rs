//! Only this worker owns the staging file. A pause awaits a new explicit
//! command without blocking an executor thread or retaining a live reader.
use super::{super::session::Selection, checkpoint::Slot};
use async_channel::{Receiver, Sender};
use iris_app::{
    download::{Download, DownloadError, DownloadStep},
    resources::{ReadError, ReadPurpose},
};
use iris_base::fs_util::new_file::NewFile;
use iris_plugin_host::ProfileMode;
use std::time::Instant;

#[derive(Debug, Copy, Clone)]
pub(super) enum Command {
    Continue,
    Pause,
    Resume,
    Keep,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(super) enum Start {
    New,
    Restore,
    Discard,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(super) enum Outcome {
    Saved,
    Retained,
    Discarded,
}

#[derive(Debug)]
pub(super) enum Update {
    More {
        confirmed: u64,
        can_pause: bool,
    },
    Paused {
        confirmed: u64,
        reason: Option<DownloadError>,
        can_retain: bool,
    },
    Finished(Result<Outcome, DownloadError>),
}

async fn notify(events: &Sender<Update>, update: Update) -> Result<(), DownloadError> {
    events.send(update).await.map_err(|_| DownloadError::Closed)
}

async fn command(commands: &Receiver<Command>, expires: Instant) -> Result<Command, DownloadError> {
    let next = commands.recv().await.map_err(|_| ReadError::Revoked)?;
    if commands.is_closed() {
        return Err(ReadError::Revoked.into());
    }
    if Instant::now() >= expires {
        return Err(ReadError::Expired.into());
    }
    Ok(next)
}

pub(super) async fn save(
    file: Selection,
    target: NewFile,
    start: Start,
    mut slot: Option<Slot>,
    commands: Receiver<Command>,
    events: &Sender<Update>,
) -> Result<Outcome, DownloadError> {
    let writer = slot
        .as_ref()
        .map(|slot| slot.guard(file.source.profile_id()))
        .transpose()?;
    let wake = commands.clone();
    let _withdrawal = file.source.on_revoke(move || {
        wake.close();
        if let Some(guard) = &writer {
            guard.cancel();
        }
    })?;
    let grant = || {
        file.source
            .grant(ReadPurpose::Download, 0..file.size, file.expires)
    };
    if commands.is_closed() {
        return Err(DownloadError::Closed);
    }
    if Instant::now() >= file.expires {
        return Err(ReadError::Expired.into());
    }
    let saved = slot.as_ref().and_then(Slot::saved);
    let confirmed = match (start, saved) {
        (Start::New, None) => 0,
        (Start::Restore, Some(receipt)) => {
            if !Download::matches_checkpoint(&file.source, &target, receipt) {
                return Err(ReadError::Changed.into());
            }
            receipt.confirmed()
        }
        (Start::Discard, Some(receipt)) => {
            // Check the owner before opening a stage. Then keep the file lock
            // across the second revision check: another window may have claimed
            // and re-retained even an identical prefix since this picker ran.
            let owner = slot.as_ref().ok_or(DownloadError::CheckpointUnavailable)?;
            owner.check().await?;
            let allowed = || !commands.is_closed() && Instant::now() < file.expires;
            let probe = target.prepare_discard(receipt, allowed)?;
            owner.check().await?;
            probe.discard(allowed)?;
            // A discard never mints a download grant. If clearing the record
            // fails, an explicit retry can retire the already absent stage.
            slot.as_mut()
                .ok_or(DownloadError::CheckpointUnavailable)?
                .replace(None)
                .await?;
            return Ok(Outcome::Discarded);
        }
        _ => return Err(DownloadError::CheckpointUnavailable),
    };
    let required = file.size.checked_sub(confirmed).ok_or(ReadError::Changed)?;
    // A full disk before the first read should not throw away the selected
    // target or issue even one request. Only an explicit resume retries it.
    while let Err(error) = target.check_space(required) {
        let error = DownloadError::from(error);
        if error != DownloadError::WaitingForSpace {
            return Err(error);
        }
        notify(
            events,
            Update::Paused {
                confirmed,
                reason: Some(error),
                can_retain: false,
            },
        )
        .await?;
        if !matches!(command(&commands, file.expires).await?, Command::Resume) {
            return Err(ReadError::Revoked.into());
        }
    }
    if let Some(owner) = &slot {
        owner.check().await?;
    }
    let mut download = if let Some(receipt) = saved {
        let probe = Download::reopen(ProfileMode::Normal, grant()?, target, receipt)?;
        probe.check()?;
        slot.as_mut()
            .ok_or(DownloadError::CheckpointUnavailable)?
            .replace(None)
            .await?;
        probe.claim()?
    } else {
        Download::start(ProfileMode::Normal, grant()?, target, None)?
    };
    loop {
        if commands.is_closed() {
            return Err(DownloadError::Closed);
        }
        let mut reason = match download.advance() {
            Ok(DownloadStep::More { confirmed, .. }) => {
                notify(
                    events,
                    Update::More {
                        confirmed,
                        can_pause: download.can_pause(),
                    },
                )
                .await?;
                // A queued pause takes effect before the next read.
                match command(&commands, file.expires).await? {
                    Command::Continue => continue,
                    Command::Pause => None,
                    _ => return Err(ReadError::Revoked.into()),
                }
            }
            Ok(DownloadStep::Saved { .. }) => return Ok(Outcome::Saved),
            Err(error @ (DownloadError::WaitingForNetwork | DownloadError::WaitingForSpace)) => {
                if !download.can_pause() {
                    return Err(DownloadError::NotResumable);
                }
                Some(error)
            }
            Err(error) => return Err(error),
        };
        let mut paused = download.pause()?;
        loop {
            let can_retain = slot.is_some() && paused.can_retain();
            notify(
                events,
                Update::Paused {
                    confirmed: paused.confirmed(),
                    reason,
                    can_retain,
                },
            )
            .await?;
            match command(&commands, file.expires).await? {
                Command::Resume => break,
                Command::Keep if can_retain => {
                    let receipt = paused.checkpoint()?;
                    let slot = slot.as_mut().ok_or(DownloadError::CheckpointUnavailable)?;
                    if let Err(error) = slot.replace(Some(receipt)).await {
                        // A busy writer or a competing window must not cost
                        // this user their still valid in-session checkpoint.
                        reason = Some(error);
                        continue;
                    }
                    paused.leave_checkpoint();
                    return Ok(Outcome::Retained);
                }
                _ => return Err(ReadError::Revoked.into()),
            }
        }
        if let Some(owner) = &slot {
            owner.check().await?;
        }
        download = paused.resume(ProfileMode::Normal, grant()?)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::resources::{MAX_READ_BYTES, ReadSource, ResourceId};
    use iris_base::rt::CancelToken;
    use std::time::{Duration, Instant};

    #[test]
    fn an_expired_or_withdrawn_decision_cannot_be_resumed_from_the_command_queue() {
        for next in [
            Command::Resume,
            Command::Keep,
            Command::Continue,
            Command::Pause,
        ] {
            let (send, control) = async_channel::bounded(1);
            send.try_send(next).unwrap();
            let result = futures::executor::block_on(command(&control, Instant::now()));
            assert_eq!(result.err(), Some(DownloadError::Read(ReadError::Expired)));
            send.try_send(next).unwrap();
            send.close();
            let result = futures::executor::block_on(command(
                &control,
                Instant::now() + Duration::from_secs(30),
            ));
            assert_eq!(result.err(), Some(DownloadError::Read(ReadError::Revoked)));
        }
    }

    #[derive(Clone, Copy)]
    enum AfterPause {
        Resume,
        Cancel,
        Conflict,
        Disconnect,
    }

    fn run(after: AfterPause) {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("selected.bin");
        let target = NewFile::selected(&path).unwrap();
        let size = MAX_READ_BYTES as u64 + 1;
        let data = vec![7; size as usize];
        let id = ResourceId {
            profile: 1,
            account: 0,
            source: 1,
            object: 1,
            revision: 1,
            representation: 0,
        };
        let source = ReadSource::from_bytes(id, data.clone().into());
        let token = CancelToken::new();
        source.revoke_with(&token).unwrap();
        let file = Selection {
            title: "selected".to_owned(),
            source,
            size,
            expires: Instant::now() + Duration::from_secs(60),
        };
        let (send, commands) = async_channel::bounded(1);
        let (events, receive) = async_channel::bounded(1);
        let result = futures::executor::block_on(async {
            let work = async move { save(file, target, Start::New, None, commands, &events).await };
            let user = async {
                assert!(
                    matches!(receive.recv().await,Ok(Update::More{confirmed,can_pause:true}) if confirmed==size-1)
                );
                assert!(!path.exists());
                send.send(Command::Pause).await.unwrap();
                assert!(
                    matches!(receive.recv().await,Ok(Update::Paused{confirmed,reason:None,can_retain:false}) if confirmed==size-1)
                );
                assert!(!path.exists());
                match after {
                    AfterPause::Disconnect => {
                        token.cancel();
                        assert!(send.is_closed());
                    }
                    AfterPause::Cancel => {
                        send.close();
                    }
                    AfterPause::Conflict => {
                        std::fs::write(&path, b"keep").unwrap();
                        send.send(Command::Resume).await.unwrap();
                    }
                    AfterPause::Resume => send.send(Command::Resume).await.unwrap(),
                }
            };
            futures::join!(work, user).0
        });
        let count = root.path().read_dir().unwrap().count();
        match after {
            AfterPause::Resume => {
                assert_eq!(result, Ok(Outcome::Saved));
                assert_eq!(std::fs::read(&path).unwrap(), data);
                assert_eq!(count, 1);
            }
            AfterPause::Conflict => {
                assert!(result.is_err());
                assert_eq!(std::fs::read(&path).unwrap(), b"keep");
                assert_eq!(count, 1);
            }
            AfterPause::Cancel | AfterPause::Disconnect => {
                assert!(result.is_err());
                assert_eq!(count, 0);
            }
        }
    }

    #[test]
    fn the_window_must_resume_a_verified_prefix_and_cannot_overwrite_an_intervening_file() {
        run(AfterPause::Resume);
        run(AfterPause::Conflict);
    }

    #[test]
    fn closing_the_window_or_disconnecting_releases_a_paused_stage() {
        run(AfterPause::Cancel);
        run(AfterPause::Disconnect);
    }
}
