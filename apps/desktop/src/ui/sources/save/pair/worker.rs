//! One background task for two explicitly reviewed outputs. Wait between
//! rounds for foreground acknowledgement. Never wait on a paused member.
mod restore;

use super::{Selection, Slot, Start};
use async_channel::{Receiver, Sender};
use iris_app::{
    download::{Download, DownloadError, DownloadStep, PausedDownload},
    resources::{MAX_READ_BYTES, ReadError, ReadPurpose},
};
use iris_base::{fs_util::new_file::NewFile, rt::CancelToken};
use iris_plugin_host::ProfileMode;
use std::time::Instant;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Op {
    #[default]
    Continue,
    Pause,
    Resume,
    Keep,
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Status {
    Writing(bool),
    Paused(Option<DownloadError>),
    Retained,
    Finished(Result<()>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Progress {
    pub confirmed: u64,
    pub status: Status,
    pub can_retain: bool,
}

impl Progress {
    pub fn finished(self) -> bool {
        matches!(self.status, Status::Retained | Status::Finished(_))
    }
}

type Result<T> = std::result::Result<T, DownloadError>;

enum Step {
    Waiting(NewFile),
    Active(Download),
    Paused(PausedDownload, Option<DownloadError>),
    Retained,
    Finished(Result<()>),
}

struct Item {
    cancel: CancelToken,
    confirmed: u64,
    step: Step,
}

impl Item {
    fn new(target: NewFile, cancel: CancelToken) -> Self {
        Self {
            cancel,
            confirmed: 0,
            step: Step::Waiting(target),
        }
    }

    fn progress(&self, total: u64, persistent: bool) -> Progress {
        let status = match &self.step {
            Step::Waiting(_) => Status::Paused(Some(DownloadError::WaitingForSpace)),
            Step::Active(job) => Status::Writing(
                job.can_pause() && total.saturating_sub(self.confirmed) > MAX_READ_BYTES as u64,
            ),
            Step::Paused(_, reason) => Status::Paused(*reason),
            Step::Retained => Status::Retained,
            Step::Finished(result) => Status::Finished(*result),
        };
        Progress {
            confirmed: self.confirmed,
            status,
            can_retain: persistent
                && matches!(&self.step, Step::Paused(job, _) if job.can_retain()),
        }
    }

    fn change(&mut self, next: impl FnOnce(Step) -> Result<Step>) {
        if matches!(self.step, Step::Finished(_)) {
            return;
        }
        let old = std::mem::replace(&mut self.step, Step::Finished(Err(DownloadError::Closed)));
        self.step = next(old).unwrap_or_else(|e| Step::Finished(Err(e)));
    }

    fn apply(&mut self, file: &Selection, op: Op) {
        let cancel = self.cancel.clone();
        let grant = || {
            file.source
                .grant(ReadPurpose::Download, 0..file.size, file.expires)
        };
        self.change(|step| {
            if cancel.is_cancelled() || op == Op::Cancel {
                return Err(ReadError::Revoked.into());
            }
            let download = match (step, op) {
                (Step::Waiting(target), Op::Resume) => {
                    match target.check_space(file.size).map_err(DownloadError::from) {
                        Err(DownloadError::WaitingForSpace) => return Ok(Step::Waiting(target)),
                        other => other?,
                    }
                    Download::start(ProfileMode::Normal, grant()?, target, None)?
                }
                (Step::Paused(paused, _), Op::Resume) => {
                    return paused
                        .resume_cancellable(ProfileMode::Normal, grant()?, &cancel)
                        .map(Step::Active);
                }
                (Step::Active(job), Op::Pause) => return Ok(Step::Paused(job.pause()?, None)),
                (step, _) => return Ok(step),
            };
            // Link the individual reader, never its parent ReadSource.
            cancel
                .link(&download.cancellation())
                .map_err(|_| ReadError::Revoked)?;
            Ok(Step::Active(download))
        });
    }

    fn receive(&mut self, result: Result<DownloadStep>) {
        match result {
            Ok(DownloadStep::More { confirmed, .. }) => self.confirmed = confirmed,
            Ok(DownloadStep::Saved { bytes, .. }) => {
                self.confirmed = bytes;
                self.step = Step::Finished(Ok(()));
            }
            Err(e @ (DownloadError::WaitingForNetwork | DownloadError::WaitingForSpace)) => {
                self.change(|step| match step {
                    Step::Active(job) if job.can_pause() => Ok(Step::Paused(job.pause()?, Some(e))),
                    _ => Err(DownloadError::NotResumable),
                });
            }
            Err(e) => self.step = Step::Finished(Err(e)),
        }
    }
}

/// Equal, reusable ranges share one GET. When the cursors diverge or
/// reuse is forbidden, alternate the first eligible writer each round.
fn advance([left, right]: &mut [Item; 2], turn: &mut usize) {
    if let (Step::Active(a), Step::Active(b)) = (&mut left.step, &mut right.step)
        && left.confirmed == right.confirmed
        && a.can_pause()
        && b.can_pause()
    {
        let (first, second) = if *turn == 0 {
            a.advance_together(b)
        } else {
            let (b, a) = b.advance_together(a);
            (a, b)
        };
        *turn ^= 1;
        left.receive(first);
        right.receive(second);
        return;
    }
    let mut ordered = [left, right];
    for index in [*turn, *turn ^ 1] {
        let item = &mut ordered[index];
        if let Step::Active(job) = &mut item.step {
            let result = job.advance();
            item.receive(result);
            *turn = index ^ 1;
            break;
        }
    }
}

pub(super) async fn run(
    file: Selection,
    [first, second]: [NewFile; 2],
    start: Start,
    mut slots: [Option<Slot>; 2],
    [a, b]: [CancelToken; 2],
    commands: Receiver<[Op; 2]>,
    events: &Sender<Result<[Progress; 2]>>,
) -> Result<()> {
    let persistent = slots[0].is_some();
    if persistent != slots[1].is_some()
        || start == Start::Discard
        || (start == Start::Restore && !persistent)
    {
        return Err(DownloadError::CheckpointUnavailable);
    }
    let mut guards = Vec::new();
    for slot in slots.iter().flatten() {
        if slot.saved().is_some() != (start == Start::Restore) {
            return Err(DownloadError::CheckpointUnavailable);
        }
        guards.push(slot.guard(file.source.profile_id())?);
        slot.check().await?;
    }
    let wake = commands.clone();
    let _withdrawal = file.source.on_revoke(move || {
        wake.close();
        for token in &guards {
            token.cancel();
        }
    })?;
    if commands.is_closed() {
        return Err(ReadError::Revoked.into());
    }
    if !first.different_directory(&second)? {
        return Err(DownloadError::Output(std::io::ErrorKind::AlreadyExists));
    }
    let mut items = if start == Start::Restore {
        restore::reopen(&file, [first, second], &mut slots, [a, b]).await?
    } else {
        [Item::new(first, a), Item::new(second, b)]
    };
    // Reversing the picker order must not split a shared tail. Give
    // the shorter prefix the first turn, then alternate as usual.
    let mut turn = usize::from(items[0].confirmed > items[1].confirmed);
    let mut ops = [Op::Resume; 2];
    let mut starting = true;
    loop {
        if commands.is_closed() {
            return Err(ReadError::Revoked.into());
        }
        if Instant::now() >= file.expires {
            return Err(ReadError::Expired.into());
        }
        if ops == [Op::Keep; 2] {
            if let Err(error) = restore::retain(&mut items, &mut slots).await {
                // The writer may be busy or another window may have won.
                // Keep both in-session stages until the user decides.
                for item in &mut items {
                    if let Step::Paused(_, reason) = &mut item.step {
                        *reason = Some(error);
                    }
                }
            }
        } else {
            for ((item, slot), op) in items.iter_mut().zip(&slots).zip(ops) {
                if !starting
                    && op == Op::Resume
                    && !matches!(item.step, Step::Finished(_))
                    && let Some(slot) = slot
                    && let Err(error) = slot.check().await
                {
                    item.step = Step::Finished(Err(error));
                    continue;
                }
                item.apply(&file, op);
            }
            // Acknowledge a pause, cancellation or resumed prefix before
            // blocking on a sibling's next request.
            if starting || ops == [Op::Continue; 2] {
                advance(&mut items, &mut turn);
            }
        }
        starting = false;
        let report = items.each_ref().map(|i| i.progress(file.size, persistent));
        events
            .send(Ok(report))
            .await
            .map_err(|_| DownloadError::Closed)?;
        if report.iter().all(|p| p.finished()) {
            return Ok(());
        }
        ops = commands.recv().await.map_err(|_| ReadError::Revoked)?;
    }
}
