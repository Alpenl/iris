//! Neither selected stage changes ownership until both files have been
//! rehashed under their own locks and both writer revisions still match.
use super::*;
use iris_app::download::ReopenedDownload;

const UNAVAILABLE: DownloadError = DownloadError::CheckpointUnavailable;

fn probe(
    file: &Selection,
    target: NewFile,
    slot: &Slot,
    cancel: &CancelToken,
) -> Result<(ReopenedDownload, u64)> {
    let saved = slot.saved().ok_or(UNAVAILABLE)?;
    if !Download::matches_checkpoint(&file.source, &target, saved) {
        return Err(ReadError::Changed.into());
    }
    let reader = file
        .source
        .grant(ReadPurpose::Download, 0..file.size, file.expires)?;
    let stage = Download::reopen_cancellable(ProfileMode::Normal, reader, target, saved, cancel)?;
    Ok((stage, saved.confirmed()))
}

pub(super) async fn reopen(
    file: &Selection,
    [first, second]: [NewFile; 2],
    slots: &mut [Option<Slot>; 2],
    [a, b]: [CancelToken; 2],
) -> Result<[Item; 2]> {
    let [Some(left), Some(right)] = slots else {
        return Err(UNAVAILABLE);
    };
    let (one, first_bytes) = probe(file, first, left, &a)?;
    let (two, second_bytes) = probe(file, second, right, &b)?;
    one.check()?;
    two.check()?;
    Slot::replace_checked([left, right], [None, None], [a.clone(), b.clone()]).await?;

    // Both records are retired now. Always claim both stages, even if
    // cancellation or a local conflict just retired one of the readers.
    let claim = |stage: ReopenedDownload, confirmed, cancel| Item {
        cancel,
        confirmed,
        step: match stage.claim() {
            Ok(job) => Step::Active(job),
            Err(error) => Step::Finished(Err(error)),
        },
    };
    Ok([claim(one, first_bytes, a), claim(two, second_bytes, b)])
}

pub(super) async fn retain(
    [left, right]: &mut [Item; 2],
    slots: &mut [Option<Slot>; 2],
) -> Result<()> {
    let [Some(first), Some(second)] = slots else {
        return Err(UNAVAILABLE);
    };
    match (&mut left.step, &mut right.step) {
        (Step::Paused(a, _), Step::Paused(b, _)) => {
            let saved = [Some(a.checkpoint()?), Some(b.checkpoint()?)];
            Slot::replace_checked(
                [first, second],
                saved,
                [left.cancel.clone(), right.cancel.clone()],
            )
            .await?;
        }
        (Step::Paused(a, _), Step::Finished(_)) => {
            Slot::replace_checked([first], [Some(a.checkpoint()?)], [left.cancel.clone()]).await?;
        }
        (Step::Finished(_), Step::Paused(b, _)) => {
            Slot::replace_checked([second], [Some(b.checkpoint()?)], [right.cancel.clone()])
                .await?;
        }
        _ => return Err(UNAVAILABLE),
    }
    for item in [left, right] {
        if matches!(item.step, Step::Paused(..))
            && let Step::Paused(saved, _) = std::mem::replace(&mut item.step, Step::Retained)
        {
            saved.leave_checkpoint();
        }
    }
    Ok(())
}
