//! The user explicitly picks two destinations for one selected version.
//! Only this pair shares the selection. A separate window never joins it.
#[cfg(test)]
mod tests;
mod worker;

use super::{
    super::session::{Selection, SelectionKey},
    Action, Context, Desktop, DownloadError, NewFile, Panel, ProfileClient, Save, Slot, Stage,
    Start, Window, failure, message, target,
};
use iris_base::rt::CancelToken;
use std::path::Path;
use worker::{Op, Progress, Status};

#[derive(Clone, Copy, Eq, PartialEq)]
pub(in crate::ui::sources) enum PairAction {
    Add,
    AddRestore,
    Remove,
    Confirm,
    Restore,
    Keep,
    Pause(usize),
    Resume(usize),
    Cancel(usize),
}

impl PairAction {
    pub(in crate::ui::sources) fn label(self, en: bool) -> String {
        match (self, en) {
            (Self::Add, false) => "再选一个保存目录…".into(),
            (Self::Add, true) => "Add a second folder…".into(),
            (Self::AddRestore, false) => "再选一个已有断点…".into(),
            (Self::AddRestore, true) => "Add a second checkpoint…".into(),
            (Self::Restore, false) => "确认恢复两个目标".into(),
            (Self::Restore, true) => "Confirm resume both targets".into(),
            (Self::Keep, false) => "保留暂停项的断点并断开".into(),
            (Self::Keep, true) => "Keep paused checkpoints & disconnect".into(),
            (Self::Remove, false) => "只保留目标 1".into(),
            (Self::Remove, true) => "Keep target 1 only".into(),
            (Self::Confirm, false) => "确认下载到两个位置".into(),
            (Self::Confirm, true) => "Confirm download to both".into(),
            (Self::Pause(i), false) => format!("暂停目标 {}", i + 1),
            (Self::Pause(i), true) => format!("Pause target {}", i + 1),
            (Self::Resume(i), false) => format!("继续目标 {}", i + 1),
            (Self::Resume(i), true) => format!("Resume target {}", i + 1),
            (Self::Cancel(i), false) => format!("取消目标 {}", i + 1),
            (Self::Cancel(i), true) => format!("Cancel target {}", i + 1),
        }
    }
}

pub(super) struct Review {
    pub second: String,
    selection: SelectionKey,
    targets: [NewFile; 2],
    slot: Option<Slot>,
}

impl Review {
    pub fn restoring(&self) -> bool {
        self.slot.as_ref().and_then(Slot::saved).is_some()
    }

    pub fn confirmed(&self, first: Option<&Slot>) -> [u64; 2] {
        [first, self.slot.as_ref()].map(|slot| {
            slot.and_then(Slot::saved)
                .map_or(0, |saved| saved.confirmed())
        })
    }
}

pub(super) struct Running {
    pub second: String,
    progress: [Progress; 2],
    owners: [CancelToken; 2],
    commands: async_channel::Sender<[Op; 2]>,
    in_flight: Option<[Op; 2]>,
    pending: [Op; 2],
}

impl Running {
    fn new(
        second: String,
        total: u64,
        confirmed: [u64; 2],
        commands: async_channel::Sender<[Op; 2]>,
    ) -> Self {
        Self {
            second,
            progress: confirmed.map(|confirmed| Progress {
                confirmed,
                status: Status::Writing(
                    total.saturating_sub(confirmed) > iris_app::resources::MAX_READ_BYTES as u64,
                ),
                can_retain: false,
            }),
            owners: [CancelToken::new(), CancelToken::new()],
            commands,
            in_flight: Some(
                [if confirmed == [0; 2] {
                    Op::Continue
                } else {
                    Op::Resume
                }; 2],
            ),
            pending: [Op::Continue; 2],
        }
    }

    pub fn finished(&self) -> bool {
        self.progress.iter().all(|p| p.finished())
    }

    pub fn keeping(&self) -> bool {
        self.in_flight == Some([Op::Keep; 2])
    }

    fn can_keep(&self) -> bool {
        self.in_flight.is_none()
            && !self.finished()
            && self.progress.iter().all(|p| p.finished() || p.can_retain)
    }

    pub fn changed(&self) -> bool {
        self.progress.iter().any(|p| {
            matches!(
                p.status,
                Status::Finished(Err(DownloadError::Read(
                    iris_app::resources::ReadError::Changed
                )))
            )
        })
    }

    fn intent(&self, i: usize) -> Op {
        if self.owners[i].is_cancelled() {
            Op::Cancel
        } else if self.pending[i] != Op::Continue {
            self.pending[i]
        } else {
            self.in_flight.map_or(Op::Continue, |ops| ops[i])
        }
    }

    pub fn controls(&self, add: &mut impl FnMut(Action)) {
        if self.keeping() {
            return;
        }
        if self.can_keep() {
            add(Action::Pair(PairAction::Keep));
        }
        for (i, progress) in self.progress.iter().enumerate() {
            if progress.finished() || self.intent(i) == Op::Cancel {
                continue;
            }
            add(Action::Pair(PairAction::Cancel(i)));
            if self.intent(i) == Op::Continue {
                match progress.status {
                    Status::Writing(true) => add(Action::Pair(PairAction::Pause(i))),
                    Status::Paused(_) => add(Action::Pair(PairAction::Resume(i))),
                    _ => {}
                }
            }
        }
    }

    pub fn description(&self, total: u64, en: bool) -> String {
        let line = |i: usize| {
            let p = self.progress[i];
            if en {
                let state = match (p.status, self.intent(i)) {
                    (Status::Finished(Ok(())), _) => "Saved",
                    (Status::Retained, _) => "Checkpoint kept",
                    (_, Op::Keep) => "Verifying & keeping checkpoint",
                    (Status::Finished(Err(_)), Op::Cancel) => "Cancelled",
                    (Status::Finished(Err(_)), _) => "Failed",
                    (_, Op::Pause) => "Pausing after segment",
                    (_, Op::Resume) => "Re-verifying checkpoint",
                    (_, Op::Cancel) => "Cancelling",
                    (Status::Writing(_), _) => "Downloading",
                    (Status::Paused(None), _) => "Paused",
                    (Status::Paused(Some(_)), _) => "Paused (waiting)",
                };
                return format!("Target {}  {state}  {} / {total} bytes", i + 1, p.confirmed);
            }
            let state = match (p.status, self.intent(i)) {
                (Status::Finished(Ok(())), _) => "已保存",
                (Status::Retained, _) => "已保留断点",
                (_, Op::Keep) => "正在核对并保留断点",
                (Status::Finished(Err(_)), Op::Cancel) => "已取消",
                (Status::Finished(Err(e)), _) => failure(e),
                (_, Op::Pause) => "本段结束后暂停",
                (_, Op::Resume) => "正在重新核对断点",
                (_, Op::Cancel) => "正在取消",
                (Status::Writing(_), _) => "正在下载",
                (Status::Paused(None), _) => "已暂停",
                (Status::Paused(Some(e)), _) => failure(e),
            };
            format!("目标 {}　{state}　{} / {total} 字节", i + 1, p.confirmed)
        };
        format!("{}\n{}", line(0), line(1))
    }

    /// One acknowledged round at a time. Commands for either member can
    /// arrive during a GET. Cancellation also interrupts the reader now.
    fn request(&mut self, action: PairAction) {
        if self.keeping() {
            return;
        }
        let (i, op) = match action {
            PairAction::Keep if self.can_keep() => {
                self.pending = [Op::Keep; 2];
                self.submit();
                return;
            }
            PairAction::Pause(i) => (i, Op::Pause),
            PairAction::Resume(i) => (i, Op::Resume),
            PairAction::Cancel(i) => (i, Op::Cancel),
            _ => return,
        };
        let Some(progress) = self.progress.get(i) else {
            return;
        };
        if progress.finished() {
            return;
        }
        if op == Op::Cancel {
            self.owners[i].cancel();
        } else if self.intent(i) != Op::Continue
            || !matches!(
                (op, progress.status),
                (Op::Pause, Status::Writing(true)) | (Op::Resume, Status::Paused(_))
            )
        {
            return;
        }
        self.pending[i] = op;
        self.submit();
    }

    pub fn cancel_remaining(&mut self) {
        self.request(PairAction::Cancel(0));
        self.request(PairAction::Cancel(1));
    }

    fn submit(&mut self) {
        if self.in_flight.is_some() || self.finished() {
            return;
        }
        if self.pending == [Op::Continue; 2]
            && !self
                .progress
                .iter()
                .any(|p| matches!(p.status, Status::Writing(_)))
        {
            return;
        }
        let ops = std::mem::take(&mut self.pending);
        if self.commands.try_send(ops).is_ok() {
            self.in_flight = Some(ops);
        }
    }

    fn receive(&mut self, report: Result<[Progress; 2], DownloadError>) {
        self.in_flight = None;
        for (i, p) in self.progress.iter_mut().enumerate() {
            if !p.finished() {
                match report {
                    Ok(current) => *p = current[i],
                    Err(error) => p.status = Status::Finished(Err(error)),
                }
            }
            if p.finished()
                || (matches!(p.status, Status::Paused(_)) && self.pending[i] == Op::Pause)
            {
                self.pending[i] = Op::Continue;
            }
        }
        self.submit();
    }
}

impl Save {
    pub(in crate::ui::sources) fn second_target(&self) -> Option<&str> {
        match &self.stage {
            Stage::PairReady(review) => Some(&review.second),
            Stage::Pair(jobs, _) => Some(&jobs.second),
            _ => None,
        }
    }

    pub(in crate::ui::sources) fn cancel_label(&self, en: bool) -> &'static str {
        match (&self.stage, en) {
            (Stage::Pair(jobs, _), false) if jobs.finished() => "返回目录",
            (Stage::Pair(jobs, _), true) if jobs.finished() => "Back to folder",
            (Stage::Pair(..), false) => "取消未完成项",
            (Stage::Pair(..), true) => "Cancel unfinished",
            (_, false) => "取消另存",
            (_, true) => "Cancel save",
        }
    }
}

impl Panel {
    pub(super) fn pair_action(
        &mut self,
        action: PairAction,
        index: usize,
        client: Option<ProfileClient>,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        let Some(save) = &mut self.save else { return };
        match action {
            PairAction::Add | PairAction::AddRestore => {
                let start = if action == PairAction::AddRestore {
                    Start::Restore
                } else {
                    Start::New
                };
                self.pick_second(index, client, start, window, cx)
            }
            PairAction::Remove if matches!(save.stage, Stage::PairReady(_)) => {
                let Stage::PairReady(review) = std::mem::replace(&mut save.stage, Stage::Adding)
                else {
                    return;
                };
                let [target, _] = review.targets;
                save.stage = Stage::Ready {
                    target,
                    discard: false,
                };
            }
            PairAction::Confirm | PairAction::Restore => {
                let start = if action == PairAction::Restore {
                    Start::Restore
                } else {
                    Start::New
                };
                if let Err(reason) = self.start_pair(index, start, window, cx) {
                    self.save = None;
                    self.notice = Some(reason);
                }
            }
            _ => {
                if let Stage::Pair(running, _) = &mut save.stage {
                    running.request(action);
                }
            }
        }
    }

    fn pick_second(
        &mut self,
        index: usize,
        client: Option<ProfileClient>,
        start: Start,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        let (Some(save), Some(session)) = (&mut self.save, &self.session) else {
            return;
        };
        let selection = session.selection_key(index);
        if !selection.current(Some(session), self.selected) {
            return;
        }
        let restoring = start == Start::Restore;
        let Some(first) = save.take_target(start) else {
            return;
        };
        let name = Path::new(&save.name).file_name().and_then(|s| s.to_str());
        let picked = cx.prompt_for_new_path(Path::new(""), name);
        let token = save.token.clone();
        let expires = session.expires;
        save.stage = Stage::Adding;
        save._watch = Some(cx.spawn_in(window, async move |weak, cx| {
            const OTHER: &str = "请在另一个文件夹中选择第二个位置。第一个目标已保留。";
            let rejected = if restoring {
                "第二个位置没有匹配的断点或无法核对。请重新选择原位置，也可单独恢复第一个断点。"
            } else {
                "第二个位置已有断点或无法核对。请单独处理断点或另选位置。"
            };
            let (first, candidate) = match picked.await {
                Ok(Ok(Some(path))) if !token.is_cancelled() => {
                    cx.background_executor()
                        .spawn(async move {
                            let second = target::capture(&path).map_err(|_| OTHER).and_then(
                                |(target, label)| {
                                    if first.different_directory(&target).map_err(|_| OTHER)? {
                                        Ok(Some((target, label)))
                                    } else {
                                        Err(OTHER)
                                    }
                                },
                            );
                            (first, second)
                        })
                        .await
                }
                Ok(Ok(None)) => (first, Ok(None)),
                _ => (first, Err(OTHER)),
            };
            let candidate = match candidate {
                Ok(Some((target, label))) => {
                    let slot = if let Some(client) = client.filter(ProfileClient::persistent) {
                        Slot::load(client, &target, token.clone(), expires)
                            .await
                            .map(Some)
                    } else {
                        Ok(None)
                    };
                    match slot {
                        Ok(slot) if slot.as_ref().and_then(Slot::saved).is_some() == restoring => {
                            Ok(Some((target, label, slot)))
                        }
                        _ => Err(rejected),
                    }
                }
                Ok(None) => Ok(None),
                Err(message) => Err(message),
            };
            let _ = weak.update_in(cx, |host, window, cx| {
                let Some(panel) = host.saving(&token) else {
                    return;
                };
                if !selection.current(panel.session.as_ref(), panel.selected) {
                    panel.save = None;
                    let _ = panel.rebuild(cx);
                    cx.notify();
                    return;
                }
                let Some(save) = &mut panel.save else { return };
                if !matches!(save.stage, Stage::Adding) {
                    return;
                }
                let candidate = candidate.and_then(|second| {
                    if restoring && let Some((target, _, slot)) = &second {
                        let file = panel
                            .session
                            .as_mut()
                            .and_then(|session| session.select(index).ok())
                            .ok_or(rejected)?;
                        let matches = |slot: Option<&Slot>, target: &NewFile| {
                            slot.and_then(Slot::saved).is_some_and(|receipt| {
                                iris_app::download::Download::matches_checkpoint(
                                    &file.source,
                                    target,
                                    receipt,
                                )
                            })
                        };
                        if !matches(save.slot.as_ref(), &first) || !matches(slot.as_ref(), target) {
                            return Err(rejected);
                        }
                    }
                    Ok(second)
                });
                save.stage = match candidate {
                    Ok(Some((target, second, slot))) => Stage::PairReady(Box::new(Review {
                        second,
                        selection,
                        targets: [first, target],
                        slot,
                    })),
                    other => {
                        panel.notice = other.err();
                        Stage::Ready {
                            target: first,
                            discard: false,
                        }
                    }
                };
                panel.mount(window, cx);
            });
        }));
    }

    fn start_pair(
        &mut self,
        index: usize,
        start: Start,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> Result<(), &'static str> {
        const LOST: &str = "另存授权已失效，请重新选择。";
        let save = self.save.as_mut().ok_or(LOST)?;
        let Stage::PairReady(review) = std::mem::replace(&mut save.stage, Stage::Adding) else {
            return Err(LOST);
        };
        if review.restoring() != (start == Start::Restore) {
            return Err(LOST);
        }
        let confirmed = review.confirmed(save.slot.as_ref());
        let Review {
            second,
            selection,
            targets,
            slot,
        } = *review;
        let session = self.session.as_mut().ok_or(LOST)?;
        if !selection.current(Some(session), Some(index)) {
            return Err(LOST);
        }
        let file = session.select(index).map_err(|e| message(e, false))?;
        file.source.revoke_with(&save.token).map_err(|_| LOST)?;
        let slots = [save.slot.take(), slot];
        let (send, commands) = async_channel::bounded(1);
        let (notify, events) = async_channel::bounded(1);
        let running = Running::new(second, file.size, confirmed, send);
        let owners = running.owners.clone();
        save.stage = Stage::Pair(Box::new(running), selection);
        cx.background_executor()
            .spawn(async move {
                if let Err(error) =
                    worker::run(file, targets, start, slots, owners, commands, &notify).await
                {
                    let _ = notify.send(Err(error)).await;
                }
            })
            .detach();
        let token = save.token.clone();
        save._watch = Some(cx.spawn_in(window, async move |weak, cx| {
            loop {
                let report = events.recv().await.unwrap_or(Err(DownloadError::Closed));
                if !weak
                    .update_in(cx, |host, window, cx| {
                        let Some(panel) = host.saving(&token) else {
                            return false;
                        };
                        if !selection.current(panel.session.as_ref(), panel.selected) {
                            panel.save = None;
                            let _ = panel.rebuild(cx);
                            cx.notify();
                            return false;
                        }
                        let Some(Save {
                            stage: Stage::Pair(jobs, _),
                            ..
                        }) = &mut panel.save
                        else {
                            return false;
                        };
                        let mut before = Vec::new();
                        jobs.controls(&mut |action| before.push(action));
                        jobs.receive(report);
                        let retained = jobs.progress.iter().filter(|p| p.status == Status::Retained).count();
                        if retained > 0 {
                            panel.disconnect();
                            panel.notice = Some(if retained == 2 {
                                "已保留两个断点并断开。下次请重新授权相同来源，选择原文件和两个原位置，也可分别恢复。"
                            } else {
                                "已保留暂停项的断点并断开。下次请重新授权相同来源，选择原文件和原位置。"
                            });
                            panel.mount(window, cx);
                            return false;
                        }
                        let mut after = Vec::new();
                        jobs.controls(&mut |action| after.push(action));
                        let done = jobs.finished();
                        if done || before != after {
                            panel.mount(window, cx);
                        } else {
                            cx.notify();
                        }
                        !done
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        }));
        Ok(())
    }
}
