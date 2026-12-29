//! Only this worker owns the staging file. A pause awaits a new explicit
//! command without blocking an executor thread or retaining a live reader.
use super::super::session::Selection;
use async_channel::{Receiver, Sender};
use iris_app::{
    download::{Download, DownloadError, DownloadStep},
    resources::{ReadError, ReadPurpose},
};
use iris_base::fs_util::new_file::NewFile;
use iris_plugin_host::ProfileMode;

#[derive(Copy, Clone)]
pub(super) enum Command {
    Continue,
    Pause,
    Resume,
}

pub(super) enum Update {
    More {
        confirmed: u64,
        can_pause: bool,
    },
    Paused {
        confirmed: u64,
        reason: Option<DownloadError>,
    },
    Finished(Result<(), DownloadError>),
}

async fn notify(events: &Sender<Update>, update: Update) -> Result<(), DownloadError> {
    events.send(update).await.map_err(|_| DownloadError::Closed)
}

pub(super) async fn save(
    file: Selection,
    target: NewFile,
    commands: Receiver<Command>,
    events: &Sender<Update>,
) -> Result<(), DownloadError> {
    let grant = || {
        file.source
            .grant(ReadPurpose::Download, 0..file.size, file.expires)
    };
    let mut download = Download::start(ProfileMode::Normal, grant()?, target, None)?;
    loop {
        if commands.is_closed() {
            return Err(DownloadError::Closed);
        }
        let reason = match download.advance() {
            Ok(DownloadStep::More { confirmed, .. }) => {
                notify(
                    events,
                    Update::More {
                        confirmed,
                        can_pause: download.can_pause(),
                    },
                )
                .await?;
                // The window must accept each progress receipt before
                // the next read. A queued pause takes effect here.
                match commands.recv().await {
                    Ok(Command::Continue) => continue,
                    Ok(Command::Pause) => None,
                    _ => return Err(ReadError::Revoked.into()),
                }
            }
            Ok(DownloadStep::Saved { .. }) => return Ok(()),
            Err(error @ (DownloadError::WaitingForNetwork | DownloadError::WaitingForSpace)) => {
                if !download.can_pause() {
                    return Err(DownloadError::NotResumable);
                }
                Some(error)
            }
            Err(error) => return Err(error),
        };
        let paused = download.pause()?;
        notify(
            events,
            Update::Paused {
                confirmed: paused.confirmed(),
                reason,
            },
        )
        .await?;
        if !matches!(commands.recv().await, Ok(Command::Resume)) {
            return Err(ReadError::Revoked.into());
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
            let work = async move { save(file, target, commands, &events).await };
            let user = async {
                assert!(
                    matches!(receive.recv().await,Ok(Update::More{confirmed,can_pause:true}) if confirmed==size-1)
                );
                assert!(!path.exists());
                send.send(Command::Pause).await.unwrap();
                assert!(
                    matches!(receive.recv().await,Ok(Update::Paused{confirmed,reason:None}) if confirmed==size-1)
                );
                assert!(!path.exists());
                match after {
                    AfterPause::Disconnect => {
                        token.cancel();
                        send.close();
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
                assert_eq!(result, Ok(()));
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
