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
    Remove,
    Confirm,
    Pause(usize),
    Resume(usize),
    Cancel(usize),
}

impl PairAction {
    pub(in crate::ui::sources) fn label(self) -> String {
        match self {
            Self::Add => "再选一个保存目录…".into(),
            Self::Remove => "只保留目标 1".into(),
            Self::Confirm => "确认下载到两个位置".into(),
            Self::Pause(i) => format!("暂停目标 {}", i + 1),
            Self::Resume(i) => format!("继续目标 {}", i + 1),
            Self::Cancel(i) => format!("取消目标 {}", i + 1),
        }
    }
}

pub(super) struct Review {
    pub second: String,
    selection: SelectionKey,
    targets: [NewFile; 2],
    slot: Option<Slot>,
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
    fn new(second: String, total: u64, commands: async_channel::Sender<[Op; 2]>) -> Self {
        let can_pause = total > iris_app::resources::MAX_READ_BYTES as u64;
        Self {
            second,
            progress: [Progress {
                confirmed: 0,
                status: Status::Writing(can_pause),
            }; 2],
            owners: [CancelToken::new(), CancelToken::new()],
            commands,
            in_flight: Some([Op::Continue; 2]),
            pending: [Op::Continue; 2],
        }
    }

    pub fn finished(&self) -> bool {
        self.progress
            .iter()
            .all(|p| matches!(p.status, Status::Finished(_)))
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
        for (i, progress) in self.progress.iter().enumerate() {
            if matches!(progress.status, Status::Finished(_)) || self.intent(i) == Op::Cancel {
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

    pub fn description(&self, total: u64) -> String {
        let line = |i: usize| {
            let p = self.progress[i];
            let state = match (p.status, self.intent(i)) {
                (Status::Finished(Ok(())), _) => "已保存",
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
        let (i, op) = match action {
            PairAction::Pause(i) => (i, Op::Pause),
            PairAction::Resume(i) => (i, Op::Resume),
            PairAction::Cancel(i) => (i, Op::Cancel),
            _ => return,
        };
        let Some(progress) = self.progress.get(i) else {
            return;
        };
        if matches!(progress.status, Status::Finished(_)) {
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
            if !matches!(p.status, Status::Finished(_)) {
                match report {
                    Ok(current) => *p = current[i],
                    Err(error) => p.status = Status::Finished(Err(error)),
                }
            }
            if matches!(p.status, Status::Finished(_))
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

    pub(in crate::ui::sources) fn cancel_label(&self) -> &'static str {
        match &self.stage {
            Stage::Pair(jobs, _) if jobs.finished() => "返回目录",
            Stage::Pair(..) => "取消未完成项",
            _ => "取消另存",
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
            PairAction::Add => self.pick_second(index, client, window, cx),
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
            PairAction::Confirm => {
                if let Err(reason) = self.start_pair(index, window, cx) {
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
        let Some(first) = save.take_target(Start::New) else {
            return;
        };
        let name = Path::new(&save.name).file_name().and_then(|s| s.to_str());
        let picked = cx.prompt_for_new_path(Path::new(""), name);
        let token = save.token.clone();
        let expires = session.expires;
        save.stage = Stage::Adding;
        save._watch = Some(cx.spawn_in(window, async move |weak, cx| {
            const OTHER: &str = "请在另一个文件夹中选择第二个新文件。第一个目标已保留。";
            const RECEIPT: &str = "第二个位置已有断点或无法核对。请单独处理断点或另选位置。";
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
                        Ok(slot) if slot.as_ref().and_then(Slot::saved).is_none() => {
                            Ok(Some((target, label, slot)))
                        }
                        _ => Err(RECEIPT),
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
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> Result<(), &'static str> {
        const LOST: &str = "另存授权已失效，请重新选择。";
        let save = self.save.as_mut().ok_or(LOST)?;
        let Stage::PairReady(review) = std::mem::replace(&mut save.stage, Stage::Adding) else {
            return Err(LOST);
        };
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
        let file = session.select(index).map_err(message)?;
        file.source.revoke_with(&save.token).map_err(|_| LOST)?;
        let slots = [save.slot.take(), slot];
        let (send, commands) = async_channel::bounded(1);
        let (notify, events) = async_channel::bounded(1);
        let running = Running::new(second, file.size, send);
        let owners = running.owners.clone();
        save.stage = Stage::Pair(Box::new(running), selection);
        cx.background_executor()
            .spawn(async move {
                if let Err(error) =
                    worker::run(file, targets, slots, owners, commands, &notify).await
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
